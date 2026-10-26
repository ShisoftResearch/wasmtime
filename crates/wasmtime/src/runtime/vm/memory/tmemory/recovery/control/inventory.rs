//! Complete physical stream metadata for quiescent control capture.
//!
//! Unlike ordinary recovery discovery, this retains every maintenance log and
//! data header. It reads no object bodies and establishes no commit authority.
//! The caller holds admission closed and keeps the view stable through capture.
//! This is a synchronous O(region metadata) scan with growing RAM structures.

use super::super::committed_scan::{
    CommittedScanEvent, CommittedStreamCursor, IndexedLogBlock, RecoveryLogIndex, ScanStatus,
};
use super::super::*;
use crate::runtime::transaction::persist::gc_control::ControlScope;

#[derive(Debug, Default)]
pub(crate) struct PhysicalStream {
    pub(crate) logs: Vec<IndexedLogBlock>,
    pub(crate) object_chunks: BTreeMap<u32, (u32, u32)>,
    pub(crate) undo_chunks: BTreeMap<u32, (u32, u32)>,
    pub(crate) next_log_sequence: u32,
    pub(crate) next_object_sequence: u32,
    pub(crate) next_undo_sequence: u32,
}

impl RecoveryLogIndex for PhysicalStream {
    fn block_at(
        &self,
        _: &BlockRegionBackendView<'_>,
        ordinal: usize,
    ) -> Result<Option<IndexedLogBlock>> {
        // The replay cursor revalidates each descriptor against the stable view.
        Ok(self.logs.get(ordinal).copied())
    }
}

#[derive(Debug)]
pub(crate) struct PhysicalInventory {
    pub(crate) scope: ControlScope,
    pub(crate) streams: BTreeMap<u32, PhysicalStream>,
}

impl PhysicalInventory {
    /// Observe a first capture from untrimmed history. Later captures must use
    /// the previous validated contract for streams whose prefix is gone; this
    /// method refuses to infer a genesis state from a nonzero first sequence.
    /// A final provisional transaction is an error, never a closed boundary.
    pub(crate) fn untrimmed_boundary(
        &self,
        view: &BlockRegionBackendView<'_>,
        stream: u32,
    ) -> Result<(Option<closed_cuts::ClosedLogPosition>, u64)> {
        let incarnation = view.storage_incarnation()?;
        ensure!(
            incarnation.high == self.scope.incarnation_high
                && incarnation.low == self.scope.incarnation_low,
            "capture inventory incarnation changed"
        );
        let index = self
            .streams
            .get(&stream)
            .context("stream absent from capture inventory")?;
        ensure!(
            index.logs.first().is_none_or(|log| log.sequence == 0),
            "capture requires previous authority for a removed prefix"
        );
        // Ordinary replay abandons a provisional transaction when a later
        // txid appears. Capture cannot silently cover that undo obligation:
        // this staged policy has no durable rollback-discharge carrier yet.
        // Reject both an abandoned earlier transaction and an unresolved tail.
        let mut pending = None;
        for log in &index.logs {
            let header = view.log_block_header(log.block)?;
            let meta = view.block_meta(log.block)?;
            ensure!(
                meta.is_active_or_sealed()?
                    && meta.kind()? == BlockKind::Log
                    && meta.generation == log.generation
                    && meta.chunk_start == log.block
                    && meta.chunk_blocks == 1
                    && meta.owner_thread == stream
                    && header.magic == LOG_BLOCK_MAGIC
                    && header.stream_id == stream
                    && header.block_seq == log.sequence,
                "capture log identity changed during boundary scan"
            );
            ensure!(
                header.entry_count as usize
                    <= view
                        .block_size()
                        .checked_sub(size_of::<super::super::super::durable_log::LogBlockHeader>())
                        .context("capture log block too small")?
                        / size_of::<TxLogEntry>(),
                "capture log entry count exceeds capacity"
            );
            for ordinal in 0..header.entry_count {
                let entry = view.log_block_entry(log.block, ordinal)?;
                ensure!(entry.validate_crc32(), "capture entry checksum mismatch");
                entry.role()?;
                let id = txid(entry);
                ensure!(
                    pending.is_none_or(|previous| previous == id),
                    "capture contains an abandoned transaction without rollback discharge"
                );
                pending = if is_final_lp(entry) { None } else { Some(id) };
            }
        }
        ensure!(pending.is_none(), "capture has unresolved transaction tail");
        let mut scan = CommittedStreamCursor::new(incarnation, stream);
        let mut boundary = None;
        let mut commits = 0u64;
        loop {
            let progress = scan.step(view, index, 256, &mut |event| {
                if let CommittedScanEvent::Commit { txid, after } = event {
                    commits = commits
                        .checked_add(1)
                        .context("capture commit count overflow")?;
                    boundary = Some(closed_cuts::ClosedLogPosition {
                        incarnation_high: incarnation.high,
                        incarnation_low: incarnation.low,
                        region: self.scope.region,
                        stream,
                        log_block: after.block,
                        log_generation: after.generation,
                        block_sequence: after.sequence,
                        next_entry: after.entry,
                        final_txid: txid,
                    });
                }
                Ok(())
            })?;
            match progress.status {
                ScanStatus::More => {}
                ScanStatus::Exhausted => return Ok((boundary, commits)),
                ScanStatus::AwaitingCommit => bail!("capture has unresolved transaction tail"),
            }
        }
    }

    /// Only durable log regions are accepted, not raw linear-memory regions.
    /// Recovery must have repaired interrupted allocation/retirement first.
    pub(crate) fn scan(view: &BlockRegionBackendView<'_>, region: u32) -> Result<Self> {
        let incarnation = view.storage_incarnation()?;
        let mut result = Self {
            scope: ControlScope {
                incarnation_high: incarnation.high,
                incarnation_low: incarnation.low,
                region,
            },
            streams: BTreeMap::new(),
        };
        let mut at = 0usize;
        while at < view.num_blocks() {
            let block = u32::try_from(at).context("capture block index overflow")?;
            let meta = view.block_meta(block)?;
            if !meta.is_active_or_sealed()? || meta.kind()? == BlockKind::Metadata {
                at += 1;
                continue;
            }
            ensure!(
                meta.chunk_start == block && meta.chunk_blocks > 0,
                "capture encountered an unanchored allocation span"
            );
            let count = usize::try_from(meta.chunk_blocks)?;
            let end = at.checked_add(count).context("capture extent overflow")?;
            ensure!(end <= view.num_blocks(), "capture extent exceeds region");
            for span in at..end {
                let other = view.block_meta(u32::try_from(span)?)?;
                ensure!(
                    other.is_active_or_sealed()?
                        && other.kind()? == meta.kind()?
                        && other.generation == meta.generation
                        && other.owner_thread == meta.owner_thread
                        && other.chunk_start == block
                        && other.chunk_blocks == meta.chunk_blocks
                        && other.reserved0 == 0
                        && other.reserved1 == 0,
                    "capture extent identity mismatch"
                );
            }
            match meta.kind()? {
                BlockKind::Log => {
                    let header = view.log_block_header(block)?;
                    ensure!(
                        count == 1
                            && header.magic == LOG_BLOCK_MAGIC
                            && header.stream_id == meta.owner_thread
                            && header.stream_id <= 0x3fff_ffff,
                        "capture log header identity mismatch"
                    );
                    ensure!(
                        header.entry_count as usize
                            <= view
                                .block_size()
                                .checked_sub(size_of::<
                                    super::super::super::durable_log::LogBlockHeader,
                                >())
                                .context("capture log block too small")?
                                / size_of::<TxLogEntry>(),
                        "capture log entry count exceeds capacity"
                    );
                    let stream = result.stream(header.stream_id)?;
                    let next = header
                        .block_seq
                        .checked_add(1)
                        .context("capture log sequence exhausted")?;
                    stream.logs.push(IndexedLogBlock {
                        block,
                        generation: meta.generation,
                        sequence: header.block_seq,
                    });
                    stream.next_log_sequence = stream.next_log_sequence.max(next);
                }
                BlockKind::ObjectData | BlockKind::LinearUndo => {
                    let header = view.data_chunk_header(block)?;
                    let tag = header.stream_id & 0xc000_0000;
                    ensure!(
                        header.magic == DATA_CHUNK_MAGIC
                            && header.stream_id == meta.owner_thread
                            && header.chunk_blocks == meta.chunk_blocks
                            && ((meta.kind()? == BlockKind::ObjectData && tag == 0x4000_0000)
                                || (meta.kind()? == BlockKind::LinearUndo && tag == 0x8000_0000)),
                        "capture data header identity mismatch"
                    );
                    ensure!(
                        chunk_tail_offset(view, header)? >= size_of::<DataChunkHeader>(),
                        "capture data tail precedes header"
                    );
                    let stream = result.stream(header.stream_id & 0x3fff_ffff)?;
                    let next = header
                        .chunk_seq
                        .checked_add(1)
                        .context("capture data sequence exhausted")?;
                    let (chunks, floor) = if tag == 0x4000_0000 {
                        (&mut stream.object_chunks, &mut stream.next_object_sequence)
                    } else {
                        (&mut stream.undo_chunks, &mut stream.next_undo_sequence)
                    };
                    ensure!(
                        chunks
                            .insert(header.chunk_seq, (block, meta.generation))
                            .is_none(),
                        "duplicate capture data sequence"
                    );
                    *floor = (*floor).max(next);
                }
                _ => bail!("capture encountered unsupported allocated block kind"),
            }
            at = end;
        }
        for stream in result.streams.values_mut() {
            stream.logs.sort_by_key(|log| log.sequence);
            ensure!(
                stream
                    .logs
                    .windows(2)
                    .all(|pair| pair[0].sequence != pair[1].sequence),
                "duplicate capture log sequence"
            );
        }
        Ok(result)
    }

    fn stream(&mut self, id: u32) -> Result<&mut PhysicalStream> {
        ensure!(
            id != closed_cuts::REMOVED_DIRECTORY_STREAM,
            "removed directory stream cannot enter control capture"
        );
        Ok(self.streams.entry(id).or_default())
    }
}

#[cfg(test)]
mod tests;
