//! Same-version physical redirects, discovered before any original publication
//! bytes are read. One flattened chain is retained per object/logical version;
//! repeated cleaning of that version does not grow the in-memory chain.
//!
//! Relocation logs are retained by the backend. This first quiescent protocol
//! requires source, destination, and decision in the same storage incarnation.
//! It does not replace ordinary publication duplicate checks or authorize
//! application-log retirement. The origin LP remains the chain's authority.

use super::super::durable_log::StorageIncarnation;
use super::*;
use crate::runtime::transaction::{
    GC_RELOCATION_STREAM, GcObjectRecordRef, GcRelocationRecord, read_gc_object_ref_in_view,
};
use core::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug)]
struct Chain {
    first: GcObjectRecordRef,
    last: GcObjectRecordRef,
    matched: AtomicBool,
}

#[derive(Debug, Default)]
pub(crate) struct RelocationIndex {
    chains: BTreeMap<(u64, u32), Chain>,
}

impl RelocationIndex {
    fn insert(
        &mut self,
        record: GcRelocationRecord,
        incarnation: StorageIncarnation,
    ) -> Result<()> {
        record.validate()?;
        ensure!(
            record.expected.incarnation_high == incarnation.high
                && record.expected.incarnation_low == incarnation.low
                && record.replacement.incarnation_high == incarnation.high
                && record.replacement.incarnation_low == incarnation.low
                && record.expected.region == record.replacement.region,
            "relocation recovery requires one source/destination/decision region"
        );
        let key = (record.expected.object, record.expected.version);
        if let Some(chain) = self.chains.get_mut(&key) {
            ensure!(
                chain.last == record.expected,
                "stale expected source or fork in committed GC relocation chain"
            );
            chain.last = record.replacement;
        } else {
            self.chains.insert(
                key,
                Chain {
                    first: record.expected,
                    last: record.replacement,
                    matched: AtomicBool::new(false),
                },
            );
        }
        Ok(())
    }

    /// Match only the original committed LP address and generation. Never read
    /// the expected raw bytes: those may already be retired or reused. Validate
    /// only the final replacement; intermediate copies can have been retired.
    pub(super) fn redirect(
        &self,
        region: &BlockRegionBackendView<'_>,
        entry: TxLogEntry,
    ) -> Result<TxLogEntry> {
        if entry.role()? != TxLogEntryRole::TObjectPub {
            return Ok(entry);
        }
        let Ok((_, object)) = unpack_object_granule_id(entry.logical_id) else {
            return Ok(entry);
        };
        let Some(chain) = self.chains.get(&(object, entry.version)) else {
            return Ok(entry);
        };
        if entry.data_block != chain.first.block
            || entry.data_offset != chain.first.offset
            || entry.data_block_generation() != chain.first.generation
        {
            return Ok(entry);
        }
        chain.matched.store(true, Ordering::Relaxed);
        let bytes =
            read_gc_object_ref_in_view(region, region.storage_incarnation()?, chain.last, false)?;
        let header = TxDataRecordHeader::from_bytes(&bytes[..24])?;
        ensure!(
            header.logical_id == entry.logical_id && header.version == entry.version,
            "GC relocation changed publication kind or logical version"
        );
        let mut redirected = entry;
        redirected.data_block = chain.last.block;
        redirected.data_offset = chain.last.offset;
        redirected.set_data_block_generation(chain.last.generation)?;
        redirected.seal_crc32();
        validate_gc_record_blocks(region, redirected, bytes.len() - 24)?;
        Ok(redirected)
    }

    pub(super) fn validate_origins(&self) -> Result<()> {
        ensure!(
            self.chains
                .values()
                .all(|chain| chain.matched.load(Ordering::Relaxed)),
            "committed GC relocation expected source has no matching application publication"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct LogAddress {
    block: u32,
    sequence: u32,
    generation: u32,
}

/// Bounded physical scan ordered by log sequence. It rescans block metadata to
/// find each next log block, trading reads for constant discovery RAM. One unit
/// examines one block, reads one fixed-size GCRL1, or changes scan phase. No
/// log-block vector, pending transaction vector, or GC-payload history is built.
#[derive(Debug, Default)]
pub(crate) struct RelocationScanCursor {
    seek: u32,
    found: Option<LogAddress>,
    current: Option<LogAddress>,
    entry: u32,
    previous_sequence: Option<u32>,
    previous_record: Option<(u64, u64, GcRelocationRecord)>,
    index: RelocationIndex,
    done: bool,
    poisoned: bool,
    incarnation: Option<StorageIncarnation>,
    cut: Option<super::closed_cuts::ClosedLogPosition>,
}

impl RelocationScanCursor {
    pub(crate) fn after(cut: Option<super::closed_cuts::ClosedLogPosition>) -> Self {
        Self {
            cut,
            ..Self::default()
        }
    }

    pub(crate) fn step(&mut self, view: &BlockRegionBackendView<'_>, work: usize) -> Result<bool> {
        let mut index = core::mem::take(&mut self.index);
        let incarnation = view.storage_incarnation()?;
        let result = self.step_records(view, work, &mut |record, _| {
            index.insert(record, incarnation)
        });
        self.index = index;
        result
    }

    /// Emit raw decisions into an external sorter. This path never builds the
    /// compatibility per-version chain map or reads an object destination.
    pub(crate) fn step_records(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        work: usize,
        emit: &mut dyn FnMut(GcRelocationRecord, u64) -> Result<()>,
    ) -> Result<bool> {
        ensure!(
            work > 0 && !self.poisoned,
            "relocation scan requires a positive budget and valid cursor"
        );
        let result = self.step_inner(view, work, emit);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn step_inner(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        work: usize,
        emit: &mut dyn FnMut(GcRelocationRecord, u64) -> Result<()>,
    ) -> Result<bool> {
        let incarnation = view.storage_incarnation()?;
        if self.incarnation.is_none() {
            if let Some(cut) = self.cut {
                ensure!(
                    cut.stream == GC_RELOCATION_STREAM,
                    "relocation cut stream mismatch"
                );
                cut.validate(view, 0)?;
            }
        }
        ensure!(
            self.incarnation.is_none_or(|old| old == incarnation),
            "relocation scan storage incarnation changed"
        );
        self.incarnation = Some(incarnation);
        for _ in 0..work {
            if self.done {
                return Ok(true);
            }
            if let Some(address) = self.current {
                let meta = view.block_meta(address.block)?;
                let header = view.log_block_header(address.block)?;
                ensure!(
                    meta.is_active_or_sealed()?
                        && meta.kind()? == BlockKind::Log
                        && meta.generation == address.generation
                        && header.magic == LOG_BLOCK_MAGIC
                        && header.stream_id == GC_RELOCATION_STREAM
                        && header.block_seq == address.sequence,
                    "GC relocation log identity changed"
                );
                if self.entry >= header.entry_count {
                    self.previous_sequence = Some(address.sequence);
                    self.current = None;
                    self.seek = 0;
                    self.found = None;
                    self.entry = 0;
                    continue;
                }
                let entry = view.log_block_entry(address.block, self.entry)?;
                self.entry += 1;
                ensure!(
                    entry.validate_crc32() && entry.role()? == TxLogEntryRole::Gc,
                    "corrupt or mixed GC relocation log entry"
                );
                if !is_final_lp(entry) {
                    continue;
                }
                ensure!(
                    validate_entry_data_block(view, entry)?,
                    "committed GC relocation decision data is missing"
                );
                let (offset, tail) = DataChunkIndex.locate_data_record_offset(
                    view,
                    entry.data_block,
                    entry.data_offset,
                )?;
                let data_header = TxDataRecordHeader::from_bytes(view.read(offset, 24)?)?;
                // Existing GC wrapper: sequence8 + stream4 + payload136 + CRC4.
                ensure!(
                    data_header.payload_len as usize == 152
                        && offset.checked_add(176).is_some_and(|end| end <= tail),
                    "invalid committed GC relocation decision size"
                );
                validate_gc_record_blocks(view, entry, 152)?;
                let record = RecoveredGcRecord::decode_record(
                    &view.read(offset, 176)?,
                    GC_RELOCATION_STREAM,
                    entry,
                )?;
                let relocation = GcRelocationRecord::decode(&record.payload)?;
                if let Some((epoch, sequence, previous)) = self.previous_record {
                    ensure!(
                        (record.epoch, record.sequence) >= (epoch, sequence),
                        "GC relocation decisions are not in commit order"
                    );
                    if (record.epoch, record.sequence) == (epoch, sequence) {
                        ensure!(
                            previous == relocation,
                            "conflicting duplicate GC relocation decision"
                        );
                        continue;
                    }
                }
                ensure!(
                    relocation.expected.incarnation_high == incarnation.high
                        && relocation.expected.incarnation_low == incarnation.low
                        && relocation.expected.region == 0
                        && relocation.replacement.region == 0,
                    "relocation tail storage identity mismatch"
                );
                emit(
                    relocation,
                    (u64::from(address.sequence) << 32) | u64::from(self.entry - 1),
                )?;
                self.previous_record = Some((record.epoch, record.sequence, relocation));
                continue;
            }
            if self.seek as usize == view.num_blocks() {
                let Some(next) = self.found else {
                    self.done = true;
                    continue;
                };
                ensure!(
                    self.previous_sequence.map_or(
                        next.sequence == self.cut.map_or(0, |cut| cut.block_sequence),
                        |old| old.checked_add(1) == Some(next.sequence)
                    ),
                    "GC relocation recovery requires retained contiguous decision logs"
                );
                self.current = Some(next);
                self.entry = 0;
                if let Some(cut) = self.cut {
                    if self.previous_sequence.is_none() {
                        ensure!(
                            next.block == cut.log_block && next.generation == cut.log_generation,
                            "relocation retained cut block mismatch"
                        );
                        self.entry = cut.next_entry;
                    }
                }
                continue;
            }
            let block = self.seek;
            self.seek = self
                .seek
                .checked_add(1)
                .context("relocation scan block overflow")?;
            let meta = view.block_meta(block)?;
            if !meta.is_active_or_sealed()? || meta.kind()? != BlockKind::Log {
                continue;
            }
            let header = view.log_block_header(block)?;
            if header.stream_id != GC_RELOCATION_STREAM
                || self
                    .cut
                    .is_some_and(|cut| header.block_seq < cut.block_sequence)
                || self
                    .previous_sequence
                    .is_some_and(|old| header.block_seq <= old)
            {
                continue;
            }
            ensure!(
                header.magic == LOG_BLOCK_MAGIC,
                "invalid GC relocation log magic"
            );
            if let Some(found) = self.found {
                ensure!(
                    found.sequence != header.block_seq || found.block == block,
                    "duplicate GC relocation log sequence"
                );
                if found.sequence < header.block_seq {
                    continue;
                }
            }
            self.found = Some(LogAddress {
                block,
                sequence: header.block_seq,
                generation: meta.generation,
            });
        }
        Ok(self.done)
    }

    pub(crate) fn into_index(self) -> Result<RelocationIndex> {
        ensure!(
            self.done && !self.poisoned,
            "incomplete GC relocation prepass"
        );
        Ok(self.index)
    }
}

pub(super) fn recover_relocations(
    view: &BlockRegionBackendView<'_>,
    streams: &[RecoveredStream],
) -> Result<RelocationIndex> {
    if !streams.iter().any(|s| s.stream_id == GC_RELOCATION_STREAM) {
        return Ok(RelocationIndex::default());
    }
    let mut scan = RelocationScanCursor::default();
    while !scan.step(view, 64)? {}
    scan.into_index()
}
