//! Conservative bounded retirement. GC log blocks precede GC data retirement;
//! surviving application log coordinates and commit counts are never rewritten.
use super::*;
use crate::runtime::transaction::region_runtime::{SourceKey, SourceRetirementAuthority};
use crate::runtime::vm::block_region::{
    GcBlockKind as BlockKind, GcDataRecordHeader as DataHeader, GcDataRecordRole as DataRole,
};

#[derive(Debug, Default)]
pub(crate) struct GcRetirementReport {
    pub(crate) work: usize,
    pub(crate) retired_log_blocks: Vec<u32>,
    pub(crate) retired_data_chunks: Vec<u32>,
    pub(crate) done: bool,
    /// The current candidate remains retryable; no retirement was attempted.
    pub(crate) blocked: bool,
}

/// Caller holds quiescent admission and supplies a complete transitive
/// dependency lookup. `true` means retained OR unknown; only proven obsolete
/// references may return false. Do not change the dependency cut between calls.
#[derive(Debug)]
pub(crate) struct GcHistoryRetirementCursor {
    pub(crate) anchor: GcManifestCandidate,
    pub(crate) region: u32,
    pub(crate) done: bool,
    logs: bool,
    block: u32,
    entry: u32,
    offset: usize,
    check_logs: bool,
    log_block: u32,
    log_entry: u32,
}

impl GcHistoryRetirementCursor {
    pub(crate) fn new(anchor: GcManifestCandidate) -> Self {
        Self {
            anchor,
            region: 0,
            done: false,
            logs: true,
            block: 0,
            entry: 0,
            offset: 0,
            check_logs: false,
            log_block: 0,
            log_entry: 0,
        }
    }
    pub(crate) fn next_region(&mut self) {
        self.region += 1;
        self.logs = true;
        self.block = 0;
        self.entry = 0;
        self.offset = 0;
        self.check_logs = false;
        self.log_block = 0;
        self.log_entry = 0;
        self.done = false;
    }
    fn next_block(&mut self, count: u32) -> Result<()> {
        self.block = self
            .block
            .checked_add(count)
            .context("GC retirement cursor exhausted")?;
        self.entry = 0;
        self.offset = 0;
        self.check_logs = false;
        self.log_block = 0;
        self.log_entry = 0;
        Ok(())
    }
}

#[derive(Debug, Default)]
pub(crate) struct GcObjectRetirementCursor {
    pub(crate) region: u32,
    pub(crate) done: bool,
    block: u32,
    offset: usize,
}

impl GcObjectRetirementCursor {
    pub(crate) fn next_region(&mut self) {
        self.region += 1;
        self.block = 0;
        self.offset = 0;
        self.done = false;
    }
}

impl TxDurableLog {
    pub(crate) fn retire_gc_history_step(
        &mut self,
        cursor: &mut GcHistoryRetirementCursor,
        work: usize,
        retain: &mut dyn FnMut(GcPageRef) -> Result<bool>,
    ) -> Result<GcRetirementReport> {
        ensure!(
            cursor.anchor.reference.stream == PAGED_GC_STREAM && cursor.anchor.reference.kind == 1,
            "GC retirement requires a paged manifest anchor"
        );
        self.storage.verify_gc_manifest_candidate(cursor.anchor)?;
        self.read_gc_page_ref(cursor.anchor.reference)?;
        self.storage.retire_gc_history_step(cursor, work, retain)
    }

    /// `retain(id) == false` requires completed liveness/coverage evidence.
    /// This conservatively keeps all physical versions of a retained identity.
    pub(crate) fn retire_dead_object_chunks_step(
        &mut self,
        cursor: &mut GcObjectRetirementCursor,
        work: usize,
        retain: &mut dyn FnMut(u64) -> Result<bool>,
        authority: &SourceRetirementAuthority<'_>,
    ) -> Result<GcRetirementReport> {
        if cursor.done {
            return Ok(GcRetirementReport {
                done: true,
                ..Default::default()
            });
        }
        // Verify the externally addressed region before a leaf backend uses
        // its local block coordinates with the global cursor region.
        self.storage.gc_storage_incarnation(cursor.region)?;
        self.storage
            .retire_dead_object_chunks_step(cursor, work, retain, authority)
    }
}

pub(super) fn verify_candidate_in_view(
    view: &BlockRegionBackendView<'_>,
    incarnation: StorageIncarnation,
    candidate: GcManifestCandidate,
) -> Result<()> {
    let position = candidate.position;
    let reference = candidate.reference;
    ensure!(
        position.incarnation_high == incarnation.high
            && position.incarnation_low == incarnation.low
            && reference.incarnation_high == incarnation.high
            && reference.incarnation_low == incarnation.low
            && position.region == reference.region
            && position.stream == reference.stream
            && position.stream == PAGED_GC_STREAM,
        "GC retirement anchor storage mismatch"
    );
    let meta = view.block_meta(position.log_block)?;
    let header = view.log_block_header(position.log_block)?;
    ensure!(
        meta.is_active_or_sealed()?
            && meta.kind()? == BlockKind::Log
            && meta.generation == position.log_generation
            && header.block_seq == position.block_sequence
            && header.stream_id == position.stream,
        "GC retirement anchor log generation mismatch"
    );
    let entry = view.log_block_entry(position.log_block, position.entry)?;
    ensure!(
        entry.validate_crc32()
            && entry.role()? == TxLogEntryRole::Gc
            && entry.tx_meta & 1 != 0
            && entry.logical_id == reference.epoch
            && entry.version == reference.txid
            && entry.data_block == reference.block
            && entry.data_offset == reference.offset
            && entry.data_block_generation() == reference.generation,
        "GC retirement anchor commit mismatch"
    );
    Ok(())
}

fn record_at(
    view: &BlockRegionBackendView<'_>,
    incarnation: StorageIncarnation,
    region: u32,
    block: u32,
    offset: usize,
) -> Result<(GcPageRef, usize)> {
    let chunk = view.data_chunk_header(block)?;
    let tail = chunk.tail_block_delta as usize * view.block_size() + chunk.tail_in_block as usize;
    ensure!(
        offset.checked_add(24).is_some_and(|end| end <= tail),
        "truncated GC retirement record header"
    );
    let at = block as usize * view.block_size() + offset;
    let prefix = view.read(at, 24)?;
    let header = DataHeader::from_bytes(prefix)?;
    ensure!(header.role()? == DataRole::Gc, "mixed GC retirement chunk");
    let len = 24usize
        .checked_add(header.payload_len as usize)
        .context("GC retirement record overflow")?;
    ensure!(
        (44..=64 * 1024).contains(&len) && offset.checked_add(len).is_some_and(|end| end <= tail),
        "invalid GC retirement record extent"
    );
    let bytes = view.read(at, len)?;
    let kind = match &bytes[36..40] {
        b"GCP1" => 0,
        b"GCM1" => 1,
        _ => bail!("unknown GC retirement record envelope"),
    };
    let reference = GcPageRef {
        incarnation_high: incarnation.high,
        incarnation_low: incarnation.low,
        region,
        chunk: block,
        block: block + (offset / view.block_size()) as u32,
        generation: view.block_generation(block)?,
        offset: (offset % view.block_size()) as u32,
        len: len as u32,
        stream: chunk.stream_id & 0x3fff_ffff,
        txid: header.version,
        epoch: header.logical_id,
        sequence: u64::from_le_bytes(bytes[24..32].try_into().unwrap()),
        checksum: u32::from_le_bytes(bytes[len - 4..].try_into().unwrap()),
        kind,
    };
    gc_pages::decode_addressed_record(reference, &bytes)?;
    Ok((reference, offset + len))
}

pub(super) fn retire_history_in_region<R: DurableRegionStorage>(
    log: &mut DurableRegionLog<R>,
    cursor: &mut GcHistoryRetirementCursor,
    work: usize,
    retain: &mut dyn FnMut(GcPageRef) -> Result<bool>,
) -> Result<GcRetirementReport> {
    let mut result = GcRetirementReport::default();
    while !cursor.done && result.work < work {
        let view = log.region.view();
        if cursor.block as usize >= view.num_blocks() {
            if cursor.logs {
                cursor.logs = false;
                cursor.block = 0;
                cursor.entry = 0;
                continue;
            }
            cursor.done = true;
            break;
        }
        result.work += 1;
        let meta = view.block_meta(cursor.block)?;
        if !meta.is_active_or_sealed()? || meta.chunk_start != cursor.block {
            cursor.next_block(1)?;
            continue;
        }
        if cursor.logs {
            if meta.kind()? != BlockKind::Log {
                cursor.next_block(1)?;
                continue;
            }
            let header = view.log_block_header(cursor.block)?;
            if header.stream_id != cursor.anchor.reference.stream
                || header.entry_count == 0
                || (cursor.region == cursor.anchor.position.region
                    && cursor.block == cursor.anchor.position.log_block)
            {
                cursor.next_block(1)?;
                continue;
            }
            if cursor.entry < header.entry_count {
                let entry = view.log_block_entry(cursor.block, cursor.entry)?;
                ensure!(entry.validate_crc32(), "corrupt GC history log entry");
                if entry.role()? != TxLogEntryRole::Gc || entry.tx_meta & 1 == 0 {
                    cursor.next_block(1)?;
                    continue;
                }
                let data_meta = view.block_meta(entry.data_block)?;
                let offset = (entry.data_block - data_meta.chunk_start) as usize
                    * view.block_size()
                    + entry.data_offset as usize;
                let (reference, _) = record_at(
                    &view,
                    log.storage_incarnation,
                    cursor.region,
                    data_meta.chunk_start,
                    offset,
                )?;
                if reference.kind != 1
                    || (reference.epoch, reference.sequence)
                        >= (
                            cursor.anchor.reference.epoch,
                            cursor.anchor.reference.sequence,
                        )
                    || retain(reference)?
                {
                    cursor.next_block(1)?;
                    continue;
                }
                cursor.entry += 1;
            } else {
                if log
                    .region
                    .gc_retire_generation(cursor.block, meta.generation, true)?
                {
                    #[cfg(test)]
                    observe_retirement(
                        "pgc_history",
                        "retired",
                        log.storage_incarnation,
                        cursor.region,
                        cursor.block,
                        meta.generation,
                        meta.chunk_blocks,
                        None,
                        0,
                    );
                    result.retired_log_blocks.push(cursor.block);
                }
                cursor.next_block(1)?;
            }
            continue;
        }
        if meta.kind()? != BlockKind::ObjectData {
            cursor.next_block(1)?;
            continue;
        }
        let header = view.data_chunk_header(cursor.block)?;
        if header.stream_id != (0x4000_0000 | cursor.anchor.reference.stream) {
            cursor.next_block(meta.chunk_blocks)?;
            continue;
        }
        let tail =
            header.tail_block_delta as usize * view.block_size() + header.tail_in_block as usize;
        if cursor.offset == 0 {
            cursor.offset = core::mem::size_of_val(&header);
        }
        if cursor.offset < tail && !cursor.check_logs {
            let (reference, next) = record_at(
                &view,
                log.storage_incarnation,
                cursor.region,
                cursor.block,
                cursor.offset,
            )?;
            // The caller's completed, stable dependency cut can prove orphaned
            // page images obsolete even above the selected manifest sequence.
            // Future manifest publications still require independent discovery.
            let retained = (reference.kind == 1
                && (reference.epoch, reference.sequence)
                    >= (
                        cursor.anchor.reference.epoch,
                        cursor.anchor.reference.sequence,
                    ))
                || retain(reference)?;
            #[cfg(test)]
            observe_retirement(
                "pgc_history",
                if retained {
                    "blocked_pgc_dependency_or_newer_manifest"
                } else {
                    "proven_obsolete_record"
                },
                log.storage_incarnation,
                cursor.region,
                cursor.block,
                meta.generation,
                meta.chunk_blocks,
                Some(cursor.offset as u64),
                u64::from(reference.len),
            );
            if retained {
                cursor.next_block(meta.chunk_blocks)?;
                continue;
            }
            cursor.offset = next;
            continue;
        }
        cursor.check_logs = true;
        // Confirm no surviving main-log pointer needs this physical chunk.
        if (cursor.log_block as usize) < view.num_blocks() {
            let log_meta = view.block_meta(cursor.log_block)?;
            if !log_meta.is_active_or_sealed()? || log_meta.kind()? != BlockKind::Log {
                cursor.log_block += 1;
                cursor.log_entry = 0;
                continue;
            }
            let log_header = view.log_block_header(cursor.log_block)?;
            if cursor.log_entry >= log_header.entry_count {
                cursor.log_block += 1;
                cursor.log_entry = 0;
                continue;
            }
            let entry = view.log_block_entry(cursor.log_block, cursor.log_entry)?;
            ensure!(
                entry.validate_crc32(),
                "corrupt log while validating GC retirement"
            );
            cursor.log_entry += 1;
            if entry.data_block >= cursor.block
                && entry.data_block < cursor.block + meta.chunk_blocks
                && entry.data_block_generation() == meta.generation
            {
                #[cfg(test)]
                observe_retirement(
                    "pgc_history",
                    "blocked_surviving_log_pointer",
                    log.storage_incarnation,
                    cursor.region,
                    cursor.block,
                    meta.generation,
                    meta.chunk_blocks,
                    None,
                    0,
                );
                cursor.next_block(meta.chunk_blocks)?;
            }
            continue;
        }
        if log
            .region
            .gc_retire_generation(cursor.block, meta.generation, false)?
        {
            #[cfg(test)]
            observe_retirement(
                "pgc_history",
                "retired",
                log.storage_incarnation,
                cursor.region,
                cursor.block,
                meta.generation,
                meta.chunk_blocks,
                None,
                0,
            );
            result.retired_data_chunks.push(cursor.block);
        } else {
            #[cfg(test)]
            observe_retirement(
                "pgc_history",
                "backend_refused",
                log.storage_incarnation,
                cursor.region,
                cursor.block,
                meta.generation,
                meta.chunk_blocks,
                None,
                0,
            );
        }
        cursor.next_block(meta.chunk_blocks)?;
    }
    result.done = cursor.done;
    Ok(result)
}

pub(super) fn retire_objects_in_region<R: DurableRegionStorage>(
    log: &mut DurableRegionLog<R>,
    cursor: &mut GcObjectRetirementCursor,
    work: usize,
    retain: &mut dyn FnMut(u64) -> Result<bool>,
    authority: &SourceRetirementAuthority<'_>,
) -> Result<GcRetirementReport> {
    let mut result = GcRetirementReport::default();
    while !cursor.done && result.work < work {
        let view = log.region.view();
        if cursor.block as usize >= view.num_blocks() {
            cursor.done = true;
            break;
        }
        result.work += 1;
        let meta = view.block_meta(cursor.block)?;
        if !meta.is_active_or_sealed()?
            || meta.chunk_start != cursor.block
            || meta.kind()? != BlockKind::ObjectData
        {
            cursor.block += 1;
            cursor.offset = 0;
            continue;
        }
        let header = view.data_chunk_header(cursor.block)?;
        // Recovery's relocation prepass needs final endpoints until a later
        // application/redirect checkpoint supersedes those dependencies.
        if header.stream_id == (0x4000_0000 | GC_COPY_STREAM) {
            #[cfg(test)]
            observe_retirement(
                "whole_dead",
                "blocked_recovery_copy_stream",
                log.storage_incarnation,
                cursor.region,
                cursor.block,
                meta.generation,
                meta.chunk_blocks,
                None,
                0,
            );
            cursor.block += meta.chunk_blocks;
            cursor.offset = 0;
            continue;
        }
        let tail =
            header.tail_block_delta as usize * view.block_size() + header.tail_in_block as usize;
        ensure!(
            tail <= meta.chunk_blocks as usize * view.block_size(),
            "invalid object retirement chunk tail"
        );
        if cursor.offset == 0 {
            cursor.offset = core::mem::size_of_val(&header);
        }
        if cursor.offset < tail {
            ensure!(
                cursor.offset.checked_add(24).is_some_and(|end| end <= tail),
                "truncated object retirement header"
            );
            let bytes = view.read(
                cursor.block as usize * view.block_size() + cursor.offset,
                24,
            )?;
            let record = DataHeader::from_bytes(bytes)?;
            let end = cursor
                .offset
                .checked_add(24)
                .and_then(|at| at.checked_add(record.payload_len as usize))
                .context("object retirement record overflow")?;
            ensure!(end <= tail, "object retirement record exceeds tail");
            #[cfg(feature = "transaction-address-offset")]
            let end = if record.role()? == DataRole::TObjectPub
                && crate::runtime::vm::unpack_object_granule_id(record.logical_id).is_ok()
            {
                use super::direct_chain_format::{
                    AUX_ALLOCATION_BYTES, AUX_IMMUTABLE_BYTES, CHAIN_RECORD_FLAG,
                };
                use crate::runtime::transaction::object_heap::TxObjectHeader;
                let object_at = cursor.block as usize * view.block_size() + cursor.offset + 24;
                ensure!(
                    record.payload_len as usize >= core::mem::size_of::<TxObjectHeader>(),
                    "truncated offset retirement object header"
                );
                let inner = TxObjectHeader::read_from_prefix(
                    &view.read(object_at, core::mem::size_of::<TxObjectHeader>())?,
                )?;
                ensure!(
                    inner.flags & CHAIN_RECORD_FLAG != 0
                        && inner.flags
                            & crate::runtime::transaction::direct_address::DIRECT_OBJECT_RECORD_FLAG
                            != 0
                        && inner.record_len == u64::from(record.payload_len)
                        && inner.object_id == (record.logical_id & ((1u64 << 60) - 1))
                        && inner.version == record.version
                        && inner.type_layout_id == record.type_info,
                    "offset retirement object lacks valid chain framing"
                );
                let allocation_end = end
                    .checked_add(AUX_ALLOCATION_BYTES)
                    .context("offset retirement bundle overflow")?;
                ensure!(
                    allocation_end <= tail,
                    "offset retirement bundle exceeds tail"
                );
                let aux_at = cursor.block as usize * view.block_size() + end;
                super::direct_chain_format::metadata_from_aux(
                    record,
                    &view.read(aux_at, AUX_IMMUTABLE_BYTES)?,
                )?;
                // The adjacent metadata and rebuildable cell belong to this
                // identity. They are not independent unknown records that keep
                // an otherwise wholly dead chunk alive.
                allocation_end
            } else {
                end
            };
            let refused = if record.role()? != DataRole::TObjectPub {
                true
            } else if let Ok((_, id)) =
                crate::runtime::vm::unpack_object_granule_id(record.logical_id)
            {
                retain(id)?
            } else {
                true
            };
            #[cfg(test)]
            observe_retirement(
                "whole_dead",
                if refused {
                    "retain_record"
                } else {
                    "proven_obsolete_record"
                },
                log.storage_incarnation,
                cursor.region,
                cursor.block,
                meta.generation,
                meta.chunk_blocks,
                Some(cursor.offset as u64),
                (end - cursor.offset) as u64,
            );
            cursor.offset = end;
            if !refused {
                continue;
            }
        } else {
            let key = SourceKey {
                incarnation_high: log.storage_incarnation.high,
                incarnation_low: log.storage_incarnation.low,
                region: cursor.region,
                chunk: cursor.block,
                span_blocks: meta.chunk_blocks,
                generation: meta.generation,
            };
            let Some(retired) = retire_candidate(authority, key, || {
                let result = log
                    .region
                    .gc_retire_generation(cursor.block, meta.generation, false);
                #[cfg(test)]
                protection_measurement::record(
                    "whole_dead",
                    match &result {
                        Ok(true) => "backend_retired",
                        Ok(false) => "backend_refused",
                        Err(_) => "backend_error_uncertain",
                    },
                    key,
                    None,
                    0,
                );
                result
            })?
            else {
                result.blocked = true;
                break;
            };
            if retired {
                result.retired_data_chunks.push(cursor.block);
            }
        }
        cursor.block = cursor
            .block
            .checked_add(meta.chunk_blocks)
            .context("object retirement cursor overflow")?;
        cursor.offset = 0;
    }
    result.done = cursor.done;
    Ok(result)
}

fn retire_candidate(
    authority: &SourceRetirementAuthority<'_>,
    key: SourceKey,
    retire: impl FnOnce() -> Result<bool>,
) -> Result<Option<bool>> {
    let Some(token) = authority.try_begin(key)? else {
        #[cfg(test)]
        protection_measurement::record(
            "whole_dead",
            "blocked_source_or_transition_guard",
            key,
            None,
            0,
        );
        return Ok(None);
    };
    // No gc_state/registry mutex is held during I/O. The actual exclusion token
    // spans every metadata write, flush and fence. Errors quarantine on drop.
    let retired = retire()?;
    if retired {
        token.finish_committed()?;
        #[cfg(test)]
        protection_measurement::record("whole_dead", "retired", key, None, 0);
    } else {
        token.finish_rejected()?;
    }
    Ok(Some(retired))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "../protection_measurement.rs"]
pub(crate) mod protection_measurement;

#[cfg(test)]
fn observe_retirement(
    path: &'static str,
    decision: &'static str,
    incarnation: StorageIncarnation,
    region: u32,
    block: u32,
    generation: u32,
    span_blocks: u32,
    offset: Option<u64>,
    record_bytes: u64,
) {
    protection_measurement::record(
        path,
        decision,
        SourceKey {
            incarnation_high: incarnation.high,
            incarnation_low: incarnation.low,
            region,
            chunk: block,
            generation,
            span_blocks,
        },
        offset,
        record_bytes,
    );
}
