use super::block_region::{BLOCK_SIZE, BlockRegionBackendView, MappedRegionSource};
use super::durable_log::BlockKind;
use super::{
    DATA_CHUNK_MAGIC, DataChunkHeader, LOG_BLOCK_MAGIC, PackedGranuleDomain, TxDataRecordHeader,
    TxDataRecordRole, TxLogEntry, TxLogEntryRole, packed_granule_domain, unpack_object_granule_id,
    unpack_tmemory_size_logical_id,
};
use crate::prelude::*;
#[cfg(test)]
use crate::runtime::transaction::PersistentObjectRefRaw;
use crate::runtime::transaction::{
    ObjectKind, TxObjectHeader,
    type_layout::{TypeLayoutId, TypeLayoutRegistry},
};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

#[cfg(test)]
use super::block_region::{StreamCursor, VMemoryBlockRegion};
#[cfg(test)]
use super::{DataRecordLocation, LogBlockHeader, TMemory};
use core::mem::size_of;

#[derive(Debug)]
pub(crate) struct RecoveredStream {
    pub(crate) stream_id: u32,
    pub(crate) log_blocks: Vec<u32>,
    pub(crate) data_chunks: Vec<u32>,
}

#[derive(Debug)]
pub(crate) struct RecoveryWinner {
    pub(crate) logical_id: u64,
    pub(crate) version: u32,
    pub(crate) data_block: u32,
    pub(crate) data_offset: u32,
}

#[derive(Debug)]
pub(crate) struct RecoveredRegion {
    pub(crate) streams: Vec<RecoveredStream>,
    pub(crate) winners: Vec<RecoveryWinner>,
    pub(crate) object_winners: Vec<RecoveredObjectWinner>,
    pub(crate) tmemory_size_winners: Vec<RecoveredTMemorySizeWinner>,
    pub(crate) type_layouts: TypeLayoutRegistry,
    pub(crate) root_object_ids: Vec<u64>,
    pub(crate) tmemory_undo_rollbacks: Vec<RecoveredTMemoryUndoRollback>,
    pub(crate) next_stream_id: u32,
    mapped_region_source: Option<Arc<dyn MappedRegionSource>>,
    #[cfg(test)]
    recovery_worker_nodes_for_test: Vec<Option<i32>>,
}

#[derive(Debug)]
pub(crate) struct RecoveredRegionInput {
    pub(crate) recovered: RecoveredRegion,
    pub(crate) mapped_source: Arc<dyn MappedRegionSource>,
    pub(crate) mapped_len: usize,
}

#[derive(Debug)]
pub(crate) struct CompositeMappedRegionSource {
    segments: Vec<CompositeMappedRegionSegment>,
    total_len: usize,
}

#[derive(Debug)]
struct CompositeMappedRegionSegment {
    byte_base: usize,
    byte_len: usize,
    source: Arc<dyn MappedRegionSource>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecoveredObjectWinner {
    pub(crate) object_id: u64,
    pub(crate) version: u32,
    pub(crate) kind: u16,
    pub(crate) type_layout_id: u32,
    pub(crate) data_block: u32,
    pub(crate) data_offset: u32,
    pub(crate) data_record_offset: usize,
    pub(crate) record_len: u64,
}

#[derive(Debug, Default)]
struct RecoveredClassifiedWinners {
    object_winners: Vec<RecoveredObjectWinner>,
    tmemory_size_winners: Vec<RecoveredTMemorySizeWinner>,
    root_object_ids: Vec<u64>,
}

#[derive(Debug)]
enum RecoveredWinnerClassification {
    Object(RecoveredObjectWinner),
    TMemorySize(RecoveredTMemorySizeWinner),
    Roots(Vec<u64>),
    Ignored,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecoveredTMemoryUndoRollback {
    pub(crate) logical_id: u64,
    pub(crate) version: u32,
    pub(crate) data_block: u32,
    pub(crate) data_offset: u32,
    pub(crate) old_granule_bytes: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecoveredTMemorySizeWinner {
    pub(crate) owner_instance: Option<u32>,
    pub(crate) memory_index: u32,
    pub(crate) version: u32,
    pub(crate) new_pages: u64,
}

#[derive(Debug, Default)]
struct StreamReplay {
    winners: Vec<RecoveryWinner>,
    tmemory_undo_rollbacks: Vec<RecoveredTMemoryUndoRollback>,
}

#[derive(Debug, Default)]
struct DiscoveredStreamParts {
    log_blocks: Vec<(u32, u32)>,
    data_chunks: Vec<(u32, u32)>,
}

#[derive(Debug)]
struct IndexedDataChunk {
    start_block: u32,
    end_block_exclusive: u32,
    chunk_start_byte_offset: usize,
    chunk_tail_offset: usize,
    header_boundary_offset: usize,
}

#[derive(Debug)]
struct DataChunkIndex {
    chunks: Vec<IndexedDataChunk>,
    block_to_chunk: Vec<Option<usize>>,
}

#[derive(Debug)]
struct DiscoveredRegion {
    streams: Vec<RecoveredStream>,
    data_chunk_index: DataChunkIndex,
}

#[derive(Debug, Default)]
struct PendingTransaction {
    txid: u32,
    entries: Vec<TxLogEntry>,
}

#[derive(Debug)]
struct RecoveryPhaseResult<T> {
    value: T,
    #[cfg(test)]
    worker_nodes: Vec<Option<i32>>,
}

#[derive(Debug)]
struct RecoveryWorkerBatch<T> {
    value: T,
    #[cfg(test)]
    worker_node: Option<i32>,
}

impl<T> RecoveryWorkerBatch<T> {
    fn from_current_thread(value: T) -> Self {
        Self {
            value,
            #[cfg(test)]
            worker_node: current_worker_numa_node_for_test(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RecoveryParallelism {
    Serial,
    Auto,
    Workers(usize),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RecoveryOptions {
    pub(crate) parallelism: RecoveryParallelism,
}

impl Default for RecoveryOptions {
    fn default() -> Self {
        Self {
            parallelism: RecoveryParallelism::Auto,
        }
    }
}

const RECOVERY_MAX_WORKERS: usize = 8;

#[cfg(test)]
fn current_worker_numa_node_for_test() -> Option<i32> {
    let cpu = super::numa::current_cpu().ok()?;
    super::numa::node_for_cpu(cpu).ok().flatten()
}

impl CompositeMappedRegionSource {
    fn new(segments: Vec<CompositeMappedRegionSegment>, total_len: usize) -> Self {
        Self {
            segments,
            total_len,
        }
    }
}

impl CompositeMappedRegionSegment {
    fn byte_end(&self) -> Result<usize> {
        self.byte_base
            .checked_add(self.byte_len)
            .context("composite mapped region byte range overflow")
    }
}

impl MappedRegionSource for CompositeMappedRegionSource {
    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let end = offset
            .checked_add(len)
            .context("composite mapped region slice range overflow")?;
        ensure!(
            end <= self.total_len,
            "composite mapped region slice range out of bounds"
        );
        if len == 0 {
            return f(&[]);
        }

        for segment in &self.segments {
            let segment_end = segment.byte_end()?;
            if offset < segment.byte_base || offset >= segment_end {
                continue;
            }
            ensure!(
                end <= segment_end,
                "composite mapped region slice spans multiple source regions"
            );
            return segment
                .source
                .with_mapped_slice(offset - segment.byte_base, len, f);
        }

        bail!("composite mapped region slice range out of bounds");
    }
}

fn recovery_worker_count(options: RecoveryOptions, item_count: usize) -> usize {
    if item_count <= 1 {
        return 1;
    }
    let requested = match options.parallelism {
        RecoveryParallelism::Serial => 1,
        RecoveryParallelism::Auto => std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1),
        RecoveryParallelism::Workers(workers) => workers.max(1),
    };
    requested.min(item_count).min(RECOVERY_MAX_WORKERS).max(1)
}

fn recovery_partitions(item_count: usize, worker_count: usize) -> Vec<core::ops::Range<usize>> {
    if item_count == 0 {
        return Vec::new();
    }

    let worker_count = worker_count.min(item_count).max(1);
    let chunk_len = item_count.div_ceil(worker_count);
    let mut partitions = Vec::new();
    let mut start = 0usize;
    while start < item_count {
        let end = start.saturating_add(chunk_len).min(item_count);
        partitions.push(start..end);
        start = end;
    }
    partitions
}

pub(crate) fn recover_region(
    region: &BlockRegionBackendView<'_>,
    type_layouts: TypeLayoutRegistry,
) -> Result<RecoveredRegion> {
    recover_region_with_options(region, type_layouts, RecoveryOptions::default())
}

pub(crate) fn recover_region_with_options(
    region: &BlockRegionBackendView<'_>,
    type_layouts: TypeLayoutRegistry,
    options: RecoveryOptions,
) -> Result<RecoveredRegion> {
    let discovered = discover_region(region)?;
    let mut winners = Vec::new();
    let mut tmemory_undo_rollbacks = Vec::new();

    let replays = replay_streams(
        region,
        &discovered.streams,
        &discovered.data_chunk_index,
        options,
    )?;
    #[cfg(test)]
    let mut recovery_worker_nodes_for_test = replays.worker_nodes;
    for replay in replays.value {
        tmemory_undo_rollbacks.extend(replay.tmemory_undo_rollbacks);
        winners.extend(replay.winners);
    }

    let winners = reduce_recovery_winners_vec(winners)?;
    let classified =
        classify_recovered_winners(region, &discovered.data_chunk_index, &winners, options)?;
    #[cfg(test)]
    recovery_worker_nodes_for_test.extend(classified.worker_nodes);
    let classified = classified.value;

    Ok(RecoveredRegion {
        next_stream_id: discovered
            .streams
            .iter()
            .map(|stream| stream.stream_id)
            .max()
            .unwrap_or(0)
            + 1,
        streams: discovered.streams,
        winners,
        object_winners: classified.object_winners,
        tmemory_size_winners: classified.tmemory_size_winners,
        type_layouts,
        root_object_ids: classified.root_object_ids,
        tmemory_undo_rollbacks,
        mapped_region_source: region.mapped_region_source(),
        #[cfg(test)]
        recovery_worker_nodes_for_test,
    })
}

fn reduce_recovery_winners_vec(mut winners: Vec<RecoveryWinner>) -> Result<Vec<RecoveryWinner>> {
    winners.sort_unstable_by_key(|winner| winner.logical_id);
    let mut out = Vec::<RecoveryWinner>::with_capacity(winners.len());
    for update in winners {
        let Some(current) = out.last_mut() else {
            out.push(update);
            continue;
        };
        if current.logical_id != update.logical_id {
            out.push(update);
            continue;
        }

        if current.version > update.version {
            continue;
        }
        if current.version == update.version
            && current.data_block == update.data_block
            && current.data_offset == update.data_offset
        {
            continue;
        }
        if current.version == update.version {
            if let Ok((_, object_id)) = unpack_object_granule_id(update.logical_id) {
                bail!(
                    "duplicate committed object version {} for object id {}",
                    update.version,
                    object_id
                );
            }
            bail!(
                "duplicate committed version {} for logical id {}",
                update.version,
                update.logical_id
            );
        }
        *current = update;
    }
    Ok(out)
}

fn reduce_recovered_object_winners_vec(
    mut winners: Vec<RecoveredObjectWinner>,
) -> Result<Vec<RecoveredObjectWinner>> {
    winners.sort_unstable_by_key(|winner| winner.object_id);
    let mut out = Vec::<RecoveredObjectWinner>::with_capacity(winners.len());
    for update in winners {
        let Some(current) = out.last_mut() else {
            out.push(update);
            continue;
        };
        if current.object_id != update.object_id {
            out.push(update);
            continue;
        }

        if current.version > update.version {
            continue;
        }
        if current.version == update.version && current == &update {
            continue;
        }
        if current.version == update.version {
            bail!(
                "duplicate committed object version {} for object id {}",
                update.version,
                update.object_id
            );
        }
        *current = update;
    }
    Ok(out)
}

fn merge_type_layout_registries(
    merged: &mut TypeLayoutRegistry,
    incoming: &TypeLayoutRegistry,
) -> Result<()> {
    for layout in incoming.iter() {
        merged
            .insert(layout.clone())
            .context("type layout conflict")?;
    }
    Ok(())
}

fn data_record_offset_for_location(data_block: u32, data_offset: u32) -> Result<usize> {
    let block = usize::try_from(data_block).context("recovered data block overflow")?;
    let offset = usize::try_from(data_offset).context("recovered data offset overflow")?;
    ensure!(
        offset < BLOCK_SIZE,
        "recovered data offset exceeds block size"
    );
    block
        .checked_mul(BLOCK_SIZE)
        .and_then(|base| base.checked_add(offset))
        .context("recovered data record offset overflow")
}

fn adjust_block_id(block: &mut u32, block_base: u32, what: &str) -> Result<()> {
    *block = block
        .checked_add(block_base)
        .with_context(|| format!("{what} overflow"))?;
    Ok(())
}

fn adjust_recovered_region_offsets(
    recovered: &mut RecoveredRegion,
    byte_base: usize,
    block_base: u32,
) -> Result<()> {
    for stream in &mut recovered.streams {
        for block in &mut stream.log_blocks {
            adjust_block_id(block, block_base, "merged recovered stream log block")?;
        }
        for block in &mut stream.data_chunks {
            adjust_block_id(
                block,
                block_base,
                "merged recovered stream data chunk block",
            )?;
        }
    }
    for winner in &mut recovered.winners {
        adjust_block_id(
            &mut winner.data_block,
            block_base,
            "merged recovered winner data block",
        )?;
    }
    for winner in &mut recovered.object_winners {
        adjust_block_id(
            &mut winner.data_block,
            block_base,
            "merged recovered object winner data block",
        )?;
        winner.data_record_offset = winner
            .data_record_offset
            .checked_add(byte_base)
            .context("merged recovered object winner data record offset overflow")?;
        ensure!(
            winner.data_record_offset
                == data_record_offset_for_location(winner.data_block, winner.data_offset)?,
            "recovered object winner data record offset does not match data location"
        );
    }
    for rollback in &mut recovered.tmemory_undo_rollbacks {
        adjust_block_id(
            &mut rollback.data_block,
            block_base,
            "merged recovered tmemory undo data block",
        )?;
    }
    recovered.mapped_region_source = None;
    Ok(())
}

fn classify_recovered_winners_from_source(
    source: &dyn MappedRegionSource,
    winners: &[RecoveryWinner],
) -> Result<RecoveredClassifiedWinners> {
    let mut classified = RecoveredClassifiedWinners::default();
    for winner in winners {
        let Ok(domain) = packed_granule_domain(winner.logical_id) else {
            continue;
        };
        match domain {
            PackedGranuleDomain::TMemorySize => {
                classified
                    .tmemory_size_winners
                    .push(classify_tmemory_size_winner_from_source(source, winner)?);
            }
            PackedGranuleDomain::TGlobal | PackedGranuleDomain::TTable => {
                let mut roots = classify_root_object_ids_from_source(source, winner, domain)?;
                classified.root_object_ids.append(&mut roots);
            }
            _ => {}
        }
    }
    classified.root_object_ids.sort_unstable();
    classified.root_object_ids.dedup();
    Ok(classified)
}

fn replay_streams(
    region: &BlockRegionBackendView<'_>,
    streams: &[RecoveredStream],
    data_chunk_index: &DataChunkIndex,
    options: RecoveryOptions,
) -> Result<RecoveryPhaseResult<Vec<StreamReplay>>> {
    let worker_count = recovery_worker_count(options, streams.len());
    if worker_count == 1 {
        return Ok(RecoveryPhaseResult {
            value: streams
                .iter()
                .map(|stream| replay_stream(region, stream, data_chunk_index))
                .collect::<Result<Vec<_>>>()?,
            #[cfg(test)]
            worker_nodes: Vec::new(),
        });
    }
    replay_streams_parallel(region, streams, data_chunk_index, worker_count)
}

fn replay_streams_parallel(
    region: &BlockRegionBackendView<'_>,
    streams: &[RecoveredStream],
    data_chunk_index: &DataChunkIndex,
    worker_count: usize,
) -> Result<RecoveryPhaseResult<Vec<StreamReplay>>> {
    let phase = std::thread::scope(
        |scope| -> Result<RecoveryPhaseResult<Vec<(usize, StreamReplay)>>> {
            let mut handles = Vec::new();
            for range in recovery_partitions(streams.len(), worker_count) {
                handles.push(scope.spawn(
                    move || -> Result<RecoveryWorkerBatch<Vec<(usize, StreamReplay)>>> {
                        let mut out = Vec::new();
                        for index in range {
                            out.push((
                                index,
                                replay_stream(region, &streams[index], data_chunk_index)?,
                            ));
                        }
                        Ok(RecoveryWorkerBatch::from_current_thread(out))
                    },
                ));
            }

            let mut out = Vec::new();
            #[cfg(test)]
            let mut worker_nodes = Vec::new();
            for handle in handles {
                let mut batch = handle.join().map_err(|panic| {
                    if let Some(message) = panic.downcast_ref::<&str>() {
                        format_err!("parallel recovery stream replay worker panicked: {message}")
                    } else if let Some(message) = panic.downcast_ref::<String>() {
                        format_err!("parallel recovery stream replay worker panicked: {message}")
                    } else {
                        format_err!("parallel recovery stream replay worker panicked")
                    }
                })??;
                #[cfg(test)]
                worker_nodes.push(batch.worker_node);
                out.append(&mut batch.value);
            }
            Ok(RecoveryPhaseResult {
                value: out,
                #[cfg(test)]
                worker_nodes,
            })
        },
    )?;

    let mut indexed = phase.value;
    indexed.sort_by_key(|(index, _)| *index);
    Ok(RecoveryPhaseResult {
        value: indexed.into_iter().map(|(_, replay)| replay).collect(),
        #[cfg(test)]
        worker_nodes: phase.worker_nodes,
    })
}

impl RecoveredRegion {
    pub(crate) fn committed_global_root_bindings(
        &self,
    ) -> Result<Vec<(u64, Option<crate::runtime::transaction::ObjectId>)>> {
        let source = self
            .cloned_mapped_region_source()
            .context("recovered roots have no mapped region source")?;
        let mut bindings = Vec::new();
        for winner in &self.winners {
            let domain = packed_granule_domain(winner.logical_id)?;
            ensure!(
                domain != PackedGranuleDomain::TTable,
                "checked module reopen does not support persistent tables"
            );
            if domain != PackedGranuleDomain::TGlobal {
                continue;
            }
            with_publication_payload_from_source(
                source.as_ref(),
                winner.data_block,
                winner.data_offset,
                &mut |header, _, payload| {
                    ensure!(
                        header.logical_id == winner.logical_id
                            && header.version == winner.version
                            && header.role()? == TxDataRecordRole::TObjectPub
                            && header.kind == PackedGranuleDomain::TGlobal as u16
                            && payload.len() == 8,
                        "invalid recovered global root publication"
                    );
                    let raw = u64::from_le_bytes(payload.try_into().unwrap());
                    let root = raw
                        .checked_sub(1)
                        .map(|object_index| crate::runtime::transaction::ObjectId { object_index });
                    bindings.push((winner.logical_id, root));
                    Ok(())
                },
            )?;
        }
        Ok(bindings)
    }

    pub(crate) fn merge_region_set(inputs: Vec<RecoveredRegionInput>) -> Result<RecoveredRegion> {
        ensure!(
            !inputs.is_empty(),
            "recovered region merge requires at least one input"
        );

        let mut byte_base = 0usize;
        let mut block_base = 0u32;
        let mut composite_segments = Vec::with_capacity(inputs.len());
        let mut streams = Vec::new();
        let mut winners = Vec::new();
        let mut object_winners = Vec::new();
        let mut type_layouts = TypeLayoutRegistry::default();
        let mut tmemory_undo_rollbacks = Vec::new();
        let mut next_stream_id = 0u32;
        #[cfg(test)]
        let mut recovery_worker_nodes_for_test = Vec::new();

        for mut input in inputs {
            ensure!(
                input.mapped_len % BLOCK_SIZE == 0,
                "recovered region mapped length must be block-aligned"
            );
            let block_count = input.mapped_len / BLOCK_SIZE;
            let block_count =
                u32::try_from(block_count).context("recovered region block count overflow")?;

            adjust_recovered_region_offsets(&mut input.recovered, byte_base, block_base)?;
            #[cfg(test)]
            recovery_worker_nodes_for_test.extend(
                input
                    .recovered
                    .recovery_worker_nodes_for_test
                    .iter()
                    .copied(),
            );
            winners.extend(input.recovered.winners);
            object_winners.extend(input.recovered.object_winners);
            merge_type_layout_registries(&mut type_layouts, &input.recovered.type_layouts)?;
            streams.extend(input.recovered.streams);
            tmemory_undo_rollbacks.extend(input.recovered.tmemory_undo_rollbacks);
            next_stream_id = next_stream_id.max(input.recovered.next_stream_id);
            composite_segments.push(CompositeMappedRegionSegment {
                byte_base,
                byte_len: input.mapped_len,
                source: input.mapped_source,
            });
            byte_base = byte_base
                .checked_add(input.mapped_len)
                .context("merged recovered region byte base overflow")?;
            block_base = block_base
                .checked_add(block_count)
                .context("merged recovered region block base overflow")?;
        }

        let composite_source = Arc::new(CompositeMappedRegionSource::new(
            composite_segments,
            byte_base,
        )) as Arc<dyn MappedRegionSource>;
        let winners = reduce_recovery_winners_vec(winners)?;
        let object_winners = reduce_recovered_object_winners_vec(object_winners)?;
        let classified =
            classify_recovered_winners_from_source(composite_source.as_ref(), &winners)?;

        Ok(RecoveredRegion {
            streams,
            winners,
            object_winners,
            tmemory_size_winners: classified.tmemory_size_winners,
            type_layouts,
            root_object_ids: classified.root_object_ids,
            tmemory_undo_rollbacks,
            next_stream_id,
            mapped_region_source: Some(composite_source),
            #[cfg(test)]
            recovery_worker_nodes_for_test,
        })
    }

    #[cfg(test)]
    pub(crate) fn recovery_worker_nodes_for_test(&self) -> &[Option<i32>] {
        &self.recovery_worker_nodes_for_test
    }

    pub(crate) fn committed_object_winners(&self) -> Result<Vec<RecoveredObjectWinner>> {
        Ok(self.object_winners.clone())
    }

    pub(crate) fn mapped_region_source(&self) -> Option<&dyn MappedRegionSource> {
        self.mapped_region_source.as_deref()
    }

    pub(crate) fn cloned_mapped_region_source(&self) -> Option<Arc<dyn MappedRegionSource>> {
        self.mapped_region_source.clone()
    }

    pub(crate) fn committed_file_backed_tmemory_pages(&self) -> Result<Option<u64>> {
        let mut pages: Option<u64> = None;
        for winner in &self.tmemory_size_winners {
            pages = Some(match pages {
                Some(current_pages) => current_pages.max(winner.new_pages),
                None => winner.new_pages,
            });
        }
        Ok(pages)
    }
}

impl RecoveredObjectWinner {
    pub(crate) fn with_source_record_bytes(
        &self,
        source: &dyn crate::runtime::vm::block_region::MappedRegionSource,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let payload_offset = self
            .data_record_offset
            .checked_add(size_of::<TxDataRecordHeader>())
            .context("recovered object payload offset overflow")?;
        let record_len =
            usize::try_from(self.record_len).context("recovered object record length overflow")?;
        source.with_mapped_slice(payload_offset, record_len, f)
    }

    pub(crate) fn with_view_record_bytes(
        &self,
        region: &BlockRegionBackendView<'_>,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let payload_offset = self
            .data_record_offset
            .checked_add(size_of::<TxDataRecordHeader>())
            .context("recovered object payload offset overflow")?;
        let record_len =
            usize::try_from(self.record_len).context("recovered object record length overflow")?;
        region.with_mapped_slice(payload_offset, record_len, f)
    }

    pub(crate) fn durable_data_record_len(&self) -> Result<u64> {
        self.record_len
            .checked_add(u64::try_from(size_of::<TxDataRecordHeader>()).unwrap())
            .context("recovered object durable data record length overflow")
    }
}

fn classify_recovered_winners(
    region: &BlockRegionBackendView<'_>,
    data_chunk_index: &DataChunkIndex,
    winners: &[RecoveryWinner],
    options: RecoveryOptions,
) -> Result<RecoveryPhaseResult<RecoveredClassifiedWinners>> {
    let worker_count = recovery_worker_count(options, winners.len());
    let classifications = if worker_count == 1 {
        RecoveryPhaseResult {
            value: winners
                .iter()
                .map(|winner| classify_recovered_winner(region, data_chunk_index, winner))
                .collect::<Result<Vec<_>>>()?,
            #[cfg(test)]
            worker_nodes: Vec::new(),
        }
    } else {
        classify_recovered_winners_parallel(region, data_chunk_index, winners, worker_count)?
    };
    Ok(RecoveryPhaseResult {
        value: merge_classified_winners(classifications.value)?,
        #[cfg(test)]
        worker_nodes: classifications.worker_nodes,
    })
}

fn classify_recovered_winner(
    region: &BlockRegionBackendView<'_>,
    data_chunk_index: &DataChunkIndex,
    winner: &RecoveryWinner,
) -> Result<RecoveredWinnerClassification> {
    if let Ok((domain, object_id)) = unpack_object_granule_id(winner.logical_id) {
        return Ok(RecoveredWinnerClassification::Object(
            classify_object_winner(region, data_chunk_index, winner, domain, object_id)?,
        ));
    }

    let Ok(domain) = packed_granule_domain(winner.logical_id) else {
        return Ok(RecoveredWinnerClassification::Ignored);
    };

    match domain {
        PackedGranuleDomain::TMemorySize => Ok(RecoveredWinnerClassification::TMemorySize(
            classify_tmemory_size_winner(region, data_chunk_index, winner)?,
        )),
        PackedGranuleDomain::TGlobal | PackedGranuleDomain::TTable => {
            Ok(RecoveredWinnerClassification::Roots(
                classify_root_object_ids(region, data_chunk_index, winner, domain)?,
            ))
        }
        _ => Ok(RecoveredWinnerClassification::Ignored),
    }
}

fn classify_recovered_winners_parallel(
    region: &BlockRegionBackendView<'_>,
    data_chunk_index: &DataChunkIndex,
    winners: &[RecoveryWinner],
    worker_count: usize,
) -> Result<RecoveryPhaseResult<Vec<RecoveredWinnerClassification>>> {
    let phase = std::thread::scope(
        |scope| -> Result<RecoveryPhaseResult<Vec<(usize, RecoveredWinnerClassification)>>> {
            let mut handles = Vec::new();
            for range in recovery_partitions(winners.len(), worker_count) {
                handles.push(scope.spawn(
                    move || -> Result<
                        RecoveryWorkerBatch<Vec<(usize, RecoveredWinnerClassification)>>,
                    > {
                        let mut out = Vec::new();
                        for index in range {
                            out.push((
                                index,
                                classify_recovered_winner(
                                    region,
                                    data_chunk_index,
                                    &winners[index],
                                )?,
                            ));
                        }
                        Ok(RecoveryWorkerBatch::from_current_thread(out))
                    },
                ));
            }

            let mut out = Vec::new();
            #[cfg(test)]
            let mut worker_nodes = Vec::new();
            for handle in handles {
                let mut batch = handle.join().map_err(|panic| {
                    if let Some(message) = panic.downcast_ref::<&str>() {
                        format_err!(
                            "parallel recovery winner classification worker panicked: {message}"
                        )
                    } else if let Some(message) = panic.downcast_ref::<String>() {
                        format_err!(
                            "parallel recovery winner classification worker panicked: {message}"
                        )
                    } else {
                        format_err!("parallel recovery winner classification worker panicked")
                    }
                })??;
                #[cfg(test)]
                worker_nodes.push(batch.worker_node);
                out.append(&mut batch.value);
            }
            Ok(RecoveryPhaseResult {
                value: out,
                #[cfg(test)]
                worker_nodes,
            })
        },
    )?;

    let mut indexed = phase.value;
    indexed.sort_by_key(|(index, _)| *index);
    Ok(RecoveryPhaseResult {
        value: indexed.into_iter().map(|(_, item)| item).collect(),
        #[cfg(test)]
        worker_nodes: phase.worker_nodes,
    })
}

fn merge_classified_winners(
    classifications: Vec<RecoveredWinnerClassification>,
) -> Result<RecoveredClassifiedWinners> {
    let mut object_winners = BTreeMap::<u64, RecoveredObjectWinner>::new();
    let mut tmemory_size_winners = Vec::new();
    let mut root_object_ids = Vec::new();

    for item in classifications {
        match item {
            RecoveredWinnerClassification::Object(candidate) => {
                match object_winners.get(&candidate.object_id) {
                    Some(current) if current.version > candidate.version => {}
                    Some(current) if current.version == candidate.version => {
                        bail!(
                            "duplicate committed object version {} for object id {}",
                            candidate.version,
                            candidate.object_id
                        );
                    }
                    _ => {
                        object_winners.insert(candidate.object_id, candidate);
                    }
                }
            }
            RecoveredWinnerClassification::TMemorySize(winner) => {
                tmemory_size_winners.push(winner);
            }
            RecoveredWinnerClassification::Roots(mut roots) => {
                root_object_ids.append(&mut roots);
            }
            RecoveredWinnerClassification::Ignored => {}
        }
    }

    root_object_ids.sort_unstable();
    root_object_ids.dedup();
    Ok(RecoveredClassifiedWinners {
        object_winners: object_winners.into_values().collect(),
        tmemory_size_winners,
        root_object_ids,
    })
}

fn classify_object_winner(
    region: &BlockRegionBackendView<'_>,
    data_chunk_index: &DataChunkIndex,
    winner: &RecoveryWinner,
    domain: PackedGranuleDomain,
    object_id: u64,
) -> Result<RecoveredObjectWinner> {
    let mut candidate = None;
    with_publication_payload(
        region,
        data_chunk_index,
        winner.data_block,
        winner.data_offset,
        &mut |data_header, data_record_offset, record_bytes| {
            ensure!(
                data_header.logical_id == winner.logical_id,
                "recovered object publication logical id does not match log winner"
            );
            ensure!(
                data_header.version == winner.version,
                "recovered object publication version does not match log winner"
            );
            ensure!(
                data_header.role()? == TxDataRecordRole::TObjectPub,
                "recovered object publication data record has non-publication role"
            );
            ensure!(
                data_header.kind == domain as u16,
                "recovered object publication kind does not match object domain"
            );
            let object_header = TxObjectHeader::read_from_prefix(record_bytes)?;
            ensure!(
                object_header.object_id == object_id,
                "recovered object record id does not match logical id"
            );
            ensure!(
                object_header.version == winner.version,
                "recovered object record version does not match log winner"
            );
            ensure!(
                data_header.type_info == object_header.type_layout_id,
                "recovered object publication outer type layout id does not match object record"
            );
            ensure!(
                object_domain_matches_object_kind(domain, object_header.kind),
                "recovered object publication outer kind does not match object record kind"
            );
            TypeLayoutId::new(object_header.type_layout_id)
                .context("recovered object record type layout id cannot be zero")?;
            candidate = Some(RecoveredObjectWinner {
                object_id,
                version: winner.version,
                kind: object_header.kind,
                type_layout_id: object_header.type_layout_id,
                data_block: winner.data_block,
                data_offset: winner.data_offset,
                data_record_offset,
                record_len: object_header.record_len,
            });
            Ok(())
        },
    )?;
    candidate.context("recovered object winner classification did not produce a candidate")
}

fn decode_root_object_refs(payload: &[u8]) -> Result<Vec<u64>> {
    ensure!(
        payload.len() % size_of::<u64>() == 0,
        "root object reference payload is not u64-aligned"
    );
    Ok(payload
        .chunks_exact(size_of::<u64>())
        .filter_map(|bytes| {
            let raw = u64::from_le_bytes(bytes.try_into().unwrap());
            raw.checked_sub(1)
        })
        .collect::<Vec<_>>())
}

fn classify_tmemory_size_winner(
    region: &BlockRegionBackendView<'_>,
    data_chunk_index: &DataChunkIndex,
    winner: &RecoveryWinner,
) -> Result<RecoveredTMemorySizeWinner> {
    let mut classified = None;
    with_publication_payload(
        region,
        data_chunk_index,
        winner.data_block,
        winner.data_offset,
        &mut |data_header, _, payload| {
            ensure!(
                data_header.logical_id == winner.logical_id,
                "recovered tmemory size logical id does not match log winner"
            );
            ensure!(
                data_header.version == winner.version,
                "recovered tmemory size version does not match log winner"
            );
            ensure!(
                data_header.role()? == TxDataRecordRole::TObjectPub,
                "recovered tmemory size data record has non-publication role"
            );
            ensure!(
                data_header.kind == PackedGranuleDomain::TMemorySize as u16,
                "recovered tmemory size kind does not match log winner"
            );
            ensure!(
                payload.len() == size_of::<u64>(),
                "recovered tmemory size payload must be exactly 8 bytes"
            );
            let (owner_instance, memory_index) = unpack_tmemory_size_logical_id(winner.logical_id)?;
            classified = Some(RecoveredTMemorySizeWinner {
                owner_instance,
                memory_index,
                version: winner.version,
                new_pages: u64::from_le_bytes(payload.try_into().unwrap()),
            });
            Ok(())
        },
    )?;
    classified.context("recovered tmemory size classification did not produce a candidate")
}

fn classify_root_object_ids(
    region: &BlockRegionBackendView<'_>,
    data_chunk_index: &DataChunkIndex,
    winner: &RecoveryWinner,
    expected_domain: PackedGranuleDomain,
) -> Result<Vec<u64>> {
    let mut decoded_roots = None;
    with_publication_payload(
        region,
        data_chunk_index,
        winner.data_block,
        winner.data_offset,
        &mut |data_header, _, payload| {
            ensure!(
                data_header.logical_id == winner.logical_id,
                "recovered root publication logical id does not match log winner"
            );
            ensure!(
                data_header.version == winner.version,
                "recovered root publication version does not match log winner"
            );
            ensure!(
                data_header.role()? == TxDataRecordRole::TObjectPub,
                "recovered root publication data record has non-publication role"
            );
            ensure!(
                data_header.kind == expected_domain as u16,
                "recovered root publication kind does not match granule domain"
            );
            let mut roots = decode_root_object_refs(payload)?;
            if expected_domain == PackedGranuleDomain::TGlobal {
                roots.truncate(1);
            }
            decoded_roots = Some(roots);
            Ok(())
        },
    )?;
    decoded_roots.context("recovered root publication classification did not produce roots")
}

fn object_domain_matches_object_kind(domain: PackedGranuleDomain, object_kind: u16) -> bool {
    match domain {
        PackedGranuleDomain::TStruct => object_kind == ObjectKind::Struct as u16,
        PackedGranuleDomain::TArray => object_kind == ObjectKind::Array as u16,
        _ => false,
    }
}

fn with_publication_payload_impl(
    region: &BlockRegionBackendView<'_>,
    data_chunk_index: &DataChunkIndex,
    data_block: u32,
    data_offset: u32,
    f: &mut dyn FnMut(TxDataRecordHeader, usize, &[u8]) -> Result<()>,
) -> Result<()> {
    let (record_offset, chunk_tail_offset) =
        data_chunk_index.locate_data_record_offset(region, data_block, data_offset)?;
    let mut header = None;
    region.with_mapped_slice(
        record_offset,
        size_of::<TxDataRecordHeader>(),
        &mut |bytes| {
            header = Some(TxDataRecordHeader::from_bytes(bytes)?);
            Ok(())
        },
    )?;
    let header = header.context("publication data record header was not observed")?;
    let payload_len =
        usize::try_from(header.payload_len).context("publication payload length overflow")?;
    let payload_offset = record_offset
        .checked_add(size_of::<TxDataRecordHeader>())
        .context("publication payload offset overflow")?;
    let payload_end = payload_offset
        .checked_add(payload_len)
        .context("publication payload end overflow")?;
    ensure!(
        payload_end <= chunk_tail_offset,
        "publication data record extends beyond data chunk tail"
    );
    region.with_mapped_slice(payload_offset, payload_len, &mut |payload| {
        f(header, record_offset, payload)
    })
}

fn with_publication_payload(
    region: &BlockRegionBackendView<'_>,
    data_chunk_index: &DataChunkIndex,
    data_block: u32,
    data_offset: u32,
    f: &mut dyn FnMut(TxDataRecordHeader, usize, &[u8]) -> Result<()>,
) -> Result<()> {
    with_publication_payload_impl(region, data_chunk_index, data_block, data_offset, f)
}

fn with_publication_payload_from_source(
    source: &dyn MappedRegionSource,
    data_block: u32,
    data_offset: u32,
    f: &mut dyn FnMut(TxDataRecordHeader, usize, &[u8]) -> Result<()>,
) -> Result<()> {
    let record_offset = data_record_offset_for_location(data_block, data_offset)?;
    let mut header = None;
    source.with_mapped_slice(
        record_offset,
        size_of::<TxDataRecordHeader>(),
        &mut |bytes| {
            header = Some(TxDataRecordHeader::from_bytes(bytes)?);
            Ok(())
        },
    )?;
    let header = header.context("publication data record header was not observed")?;
    let payload_len =
        usize::try_from(header.payload_len).context("publication payload length overflow")?;
    let payload_offset = record_offset
        .checked_add(size_of::<TxDataRecordHeader>())
        .context("publication payload offset overflow")?;
    source.with_mapped_slice(payload_offset, payload_len, &mut |payload| {
        f(header, record_offset, payload)
    })
}

fn classify_tmemory_size_winner_from_source(
    source: &dyn MappedRegionSource,
    winner: &RecoveryWinner,
) -> Result<RecoveredTMemorySizeWinner> {
    let mut classified = None;
    with_publication_payload_from_source(
        source,
        winner.data_block,
        winner.data_offset,
        &mut |data_header, _, payload| {
            ensure!(
                data_header.logical_id == winner.logical_id,
                "recovered tmemory size logical id does not match log winner"
            );
            ensure!(
                data_header.version == winner.version,
                "recovered tmemory size version does not match log winner"
            );
            ensure!(
                data_header.role()? == TxDataRecordRole::TObjectPub,
                "recovered tmemory size data record has non-publication role"
            );
            ensure!(
                data_header.kind == PackedGranuleDomain::TMemorySize as u16,
                "recovered tmemory size kind does not match log winner"
            );
            ensure!(
                payload.len() == size_of::<u64>(),
                "recovered tmemory size payload must be exactly 8 bytes"
            );
            let (owner_instance, memory_index) = unpack_tmemory_size_logical_id(winner.logical_id)?;
            classified = Some(RecoveredTMemorySizeWinner {
                owner_instance,
                memory_index,
                version: winner.version,
                new_pages: u64::from_le_bytes(payload.try_into().unwrap()),
            });
            Ok(())
        },
    )?;
    classified.context("recovered tmemory size classification did not produce a candidate")
}

fn classify_root_object_ids_from_source(
    source: &dyn MappedRegionSource,
    winner: &RecoveryWinner,
    expected_domain: PackedGranuleDomain,
) -> Result<Vec<u64>> {
    let mut decoded_roots = None;
    with_publication_payload_from_source(
        source,
        winner.data_block,
        winner.data_offset,
        &mut |data_header, _, payload| {
            ensure!(
                data_header.logical_id == winner.logical_id,
                "recovered root publication logical id does not match log winner"
            );
            ensure!(
                data_header.version == winner.version,
                "recovered root publication version does not match log winner"
            );
            ensure!(
                data_header.role()? == TxDataRecordRole::TObjectPub,
                "recovered root publication data record has non-publication role"
            );
            ensure!(
                data_header.kind == expected_domain as u16,
                "recovered root publication kind does not match granule domain"
            );
            let mut roots = decode_root_object_refs(payload)?;
            if expected_domain == PackedGranuleDomain::TGlobal {
                roots.truncate(1);
            }
            decoded_roots = Some(roots);
            Ok(())
        },
    )?;
    decoded_roots.context("recovered root publication classification did not produce roots")
}

fn validated_chunk_blocks(
    region: &BlockRegionBackendView<'_>,
    cursor: usize,
    start_block: u32,
    header: DataChunkHeader,
) -> Result<usize> {
    let chunk_blocks = usize::try_from(header.chunk_blocks)
        .context("transactional data chunk block count overflow")?;
    ensure!(
        chunk_blocks > 0,
        "transactional data chunk at block {start_block} has zero blocks"
    );
    ensure!(
        cursor + chunk_blocks <= region.num_blocks(),
        "transactional data chunk at block {start_block} exceeds region"
    );
    Ok(chunk_blocks)
}

fn chunk_tail_offset(
    region: &BlockRegionBackendView<'_>,
    header: DataChunkHeader,
) -> Result<usize> {
    let tail_block_delta = usize::try_from(header.tail_block_delta)
        .context("transactional data chunk tail block delta conversion overflow")?;
    let tail_in_block = usize::try_from(header.tail_in_block)
        .context("transactional data chunk tail offset conversion overflow")?;
    let tail = tail_block_delta
        .checked_mul(region.block_size())
        .and_then(|offset| offset.checked_add(tail_in_block))
        .context("transactional data chunk tail overflow")?;
    let capacity = usize::try_from(header.chunk_blocks)
        .context("transactional data chunk block count conversion overflow")?
        .checked_mul(region.block_size())
        .context("transactional data chunk capacity overflow")?;
    ensure!(
        tail <= capacity,
        "transactional data chunk tail exceeds chunk capacity"
    );
    Ok(tail)
}

impl DataChunkIndex {
    fn new(num_blocks: usize) -> Self {
        Self {
            chunks: Vec::new(),
            block_to_chunk: vec![None; num_blocks],
        }
    }

    fn push_chunk(
        &mut self,
        region: &BlockRegionBackendView<'_>,
        cursor: usize,
        start_block: u32,
        chunk_blocks: usize,
        header: DataChunkHeader,
    ) -> Result<()> {
        let chunk_end = cursor
            .checked_add(chunk_blocks)
            .context("transactional data chunk range overflow")?;
        let start_block_index =
            usize::try_from(start_block).context("transactional data chunk start overflow")?;
        let end_block_exclusive = start_block
            .checked_add(
                u32::try_from(chunk_blocks)
                    .context("transactional data chunk end block conversion overflow")?,
            )
            .context("transactional data chunk end block overflow")?;
        let chunk_start_byte_offset = cursor
            .checked_mul(region.block_size())
            .context("transactional data chunk byte offset overflow")?;
        let chunk_tail_offset = chunk_tail_offset(region, header)?;
        let chunk_index = self.chunks.len();

        for block in start_block_index..chunk_end {
            self.block_to_chunk[block] = Some(chunk_index);
        }

        self.chunks.push(IndexedDataChunk {
            start_block,
            end_block_exclusive,
            chunk_start_byte_offset,
            chunk_tail_offset,
            header_boundary_offset: size_of::<DataChunkHeader>(),
        });
        Ok(())
    }

    fn locate_data_record_offset(
        &self,
        region: &BlockRegionBackendView<'_>,
        data_block: u32,
        data_offset: u32,
    ) -> Result<(usize, usize)> {
        let block = usize::try_from(data_block).context("publication data block overflow")?;
        let in_block = usize::try_from(data_offset).context("publication data offset overflow")?;
        ensure!(
            in_block < region.block_size(),
            "publication data offset exceeds block size"
        );

        let chunk_index = self
            .block_to_chunk
            .get(block)
            .copied()
            .flatten()
            .context("publication data record is not inside a data chunk")?;
        let chunk = &self.chunks[chunk_index];
        let chunk_start_block =
            usize::try_from(chunk.start_block).context("publication chunk start overflow")?;
        let chunk_end_block_exclusive =
            usize::try_from(chunk.end_block_exclusive).context("publication chunk end overflow")?;
        ensure!(
            block >= chunk_start_block && block < chunk_end_block_exclusive,
            "publication data record is not inside a data chunk"
        );

        let in_chunk = block
            .checked_sub(chunk_start_block)
            .and_then(|delta| delta.checked_mul(region.block_size()))
            .and_then(|offset| offset.checked_add(in_block))
            .context("publication data record offset overflow")?;
        ensure!(
            in_chunk >= chunk.header_boundary_offset,
            "publication data record points into data chunk header"
        );
        let record_end = in_chunk
            .checked_add(size_of::<TxDataRecordHeader>())
            .context("publication data record offset overflow")?;
        ensure!(
            record_end <= chunk.chunk_tail_offset,
            "publication data record is not fully inside a data chunk"
        );

        let record_offset = chunk
            .chunk_start_byte_offset
            .checked_add(in_chunk)
            .context("publication data record offset overflow")?;
        let chunk_tail_offset = chunk
            .chunk_start_byte_offset
            .checked_add(chunk.chunk_tail_offset)
            .context("publication data record offset overflow")?;
        Ok((record_offset, chunk_tail_offset))
    }
}

fn discover_region(region: &BlockRegionBackendView<'_>) -> Result<DiscoveredRegion> {
    let mut streams = BTreeMap::<u32, DiscoveredStreamParts>::new();
    let mut data_chunk_index = DataChunkIndex::new(region.num_blocks());
    let mut block = 0usize;

    while block < region.num_blocks() {
        let start_block = u32::try_from(block).context("transactional recovery block overflow")?;
        let meta = region.block_meta(start_block)?;
        if !meta.is_active_or_sealed()? {
            block += 1;
            continue;
        }
        match region.block_magic(start_block)? {
            LOG_BLOCK_MAGIC => {
                if meta.kind()? != BlockKind::Log {
                    block += 1;
                    continue;
                }
                let header = region.log_block_header(start_block)?;
                streams
                    .entry(header.stream_id)
                    .or_default()
                    .log_blocks
                    .push((header.block_seq, start_block));
                block += 1;
            }
            DATA_CHUNK_MAGIC => {
                if !matches!(meta.kind()?, BlockKind::ObjectData | BlockKind::LinearUndo) {
                    block += 1;
                    continue;
                }
                let header = region.data_chunk_header(start_block)?;
                let chunk_blocks = validated_chunk_blocks(region, block, start_block, header)?;
                streams
                    .entry(header.stream_id)
                    .or_default()
                    .data_chunks
                    .push((header.chunk_seq, start_block));
                data_chunk_index.push_chunk(region, block, start_block, chunk_blocks, header)?;
                block += chunk_blocks;
            }
            _ => {
                block += 1;
            }
        }
    }

    Ok(DiscoveredRegion {
        streams: streams
            .into_iter()
            .map(|(stream_id, mut parts)| {
                parts.log_blocks.sort_unstable();
                parts.data_chunks.sort_unstable();
                RecoveredStream {
                    stream_id,
                    log_blocks: parts
                        .log_blocks
                        .into_iter()
                        .map(|(_, start_block)| start_block)
                        .collect(),
                    data_chunks: parts
                        .data_chunks
                        .into_iter()
                        .map(|(_, start_block)| start_block)
                        .collect(),
                }
            })
            .collect(),
        data_chunk_index,
    })
}

fn expected_data_kind(role: TxLogEntryRole) -> BlockKind {
    match role {
        TxLogEntryRole::TObjectPub => BlockKind::ObjectData,
        TxLogEntryRole::TMemoryUndo => BlockKind::LinearUndo,
    }
}

fn validate_entry_data_block(
    region: &BlockRegionBackendView<'_>,
    entry: TxLogEntry,
) -> Result<bool> {
    let meta = region.block_meta(entry.data_block)?;
    if !meta.is_active_or_sealed()? {
        return Ok(false);
    }
    if meta.kind()? != expected_data_kind(entry.role()?) {
        return Ok(false);
    }
    Ok(meta.generation == entry.data_block_generation())
}

fn replay_stream(
    region: &BlockRegionBackendView<'_>,
    stream: &RecoveredStream,
    data_chunk_index: &DataChunkIndex,
) -> Result<StreamReplay> {
    let mut replay = StreamReplay::default();
    let mut pending: Option<PendingTransaction> = None;

    for &log_block in &stream.log_blocks {
        let entries = region.log_block_entries(log_block)?;
        for entry in entries {
            ensure!(
                entry.validate_crc32(),
                "transactional recovery found corrupt log entry in stream {} block {}",
                stream.stream_id,
                log_block
            );
            let txid = txid(entry);

            if pending.as_ref().is_some_and(|txn| txn.txid != txid) {
                if let Some(txn) = pending.take() {
                    replay
                        .tmemory_undo_rollbacks
                        .extend(loose_end_tmemory_undo_rollbacks(
                            region,
                            data_chunk_index,
                            txn.entries,
                        )?);
                }
            }
            let txn = pending.get_or_insert_with(|| PendingTransaction {
                txid,
                entries: Vec::new(),
            });

            if is_final_lp(entry) {
                txn.entries.push(entry);
                for committed in &txn.entries {
                    if !validate_entry_data_block(region, *committed)? {
                        continue;
                    }
                    validate_committed_entry(region, data_chunk_index, *committed)?;
                    if committed.role()? == TxLogEntryRole::TObjectPub {
                        replay.winners.push(RecoveryWinner {
                            logical_id: committed.logical_id,
                            version: committed.version,
                            data_block: committed.data_block,
                            data_offset: committed.data_offset,
                        });
                    }
                }
                pending = None;
            } else {
                txn.entries.push(entry);
            }
        }
    }

    if let Some(txn) = pending.take() {
        replay
            .tmemory_undo_rollbacks
            .extend(loose_end_tmemory_undo_rollbacks(
                region,
                data_chunk_index,
                txn.entries,
            )?);
    }

    Ok(replay)
}

fn validate_committed_entry(
    region: &BlockRegionBackendView<'_>,
    data_chunk_index: &DataChunkIndex,
    entry: TxLogEntry,
) -> Result<()> {
    let mut data_header = None;
    with_publication_payload(
        region,
        data_chunk_index,
        entry.data_block,
        entry.data_offset,
        &mut |header, _, _| {
            data_header = Some(header);
            Ok(())
        },
    )?;
    let data_header =
        data_header.context("committed data record validation did not observe a header")?;
    ensure!(
        data_header.logical_id == entry.logical_id,
        "committed data record logical id does not match log entry"
    );
    ensure!(
        data_header.version == entry.version,
        "committed data record version does not match log entry"
    );

    match entry.role()? {
        TxLogEntryRole::TObjectPub => ensure!(
            data_header.role()? == TxDataRecordRole::TObjectPub,
            "recovered object publication data record has non-publication role"
        ),
        TxLogEntryRole::TMemoryUndo => ensure!(
            data_header.role()? == TxDataRecordRole::TMemoryUndo,
            "tmemory undo data record has non-undo role"
        ),
    }

    Ok(())
}

fn loose_end_tmemory_undo_rollbacks(
    region: &BlockRegionBackendView<'_>,
    data_chunk_index: &DataChunkIndex,
    entries: Vec<TxLogEntry>,
) -> Result<Vec<RecoveredTMemoryUndoRollback>> {
    let mut rollbacks = Vec::new();
    for entry in entries {
        if entry.role()? != TxLogEntryRole::TMemoryUndo {
            continue;
        }
        if !validate_entry_data_block(region, entry)? {
            continue;
        }
        let mut rollback = None;
        with_publication_payload(
            region,
            data_chunk_index,
            entry.data_block,
            entry.data_offset,
            &mut |data_header, _, old_granule_bytes| {
                ensure!(
                    data_header.role()? == TxDataRecordRole::TMemoryUndo,
                    "tmemory undo data record has non-undo role"
                );
                ensure!(
                    data_header.logical_id == entry.logical_id,
                    "tmemory undo logical id does not match log entry"
                );
                ensure!(
                    data_header.version == entry.version,
                    "tmemory undo version does not match log entry"
                );
                ensure!(
                    data_header.kind == PackedGranuleDomain::TMemory as u16,
                    "tmemory undo data record kind is not TMemory"
                );
                rollback = Some(RecoveredTMemoryUndoRollback {
                    logical_id: entry.logical_id,
                    version: entry.version,
                    data_block: entry.data_block,
                    data_offset: entry.data_offset,
                    old_granule_bytes: old_granule_bytes.to_vec(),
                });
                Ok(())
            },
        )?;
        rollbacks.push(rollback.context("tmemory undo rollback did not observe payload")?);
    }
    Ok(rollbacks)
}

fn txid(entry: TxLogEntry) -> u32 {
    entry.tx_meta >> 1
}

fn is_final_lp(entry: TxLogEntry) -> bool {
    (entry.tx_meta & 1) != 0
}

#[cfg(test)]
pub(crate) fn recover_region_for_test(region: &VMemoryBlockRegion) -> Result<RecoveredRegion> {
    let type_layouts = region.load_type_layout_metadata()?;
    recover_region(&region.view(), type_layouts)
}

#[cfg(test)]
pub(crate) fn recovery_worker_count_for_test(options: RecoveryOptions, item_count: usize) -> usize {
    recovery_worker_count(options, item_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::transaction::{
        ObjectPayload, ObjectValue, encode_object_record_for_test,
        type_layout::{PersistentTypeLayout, StructTraceField, TraceSlotKind, TypeLayoutId},
    };
    use crate::runtime::vm::memory::tmemory::durable_log::{BlockKind, BlockMeta};
    use crate::runtime::vm::memory::tmemory::metadata::{
        TYPE_LAYOUT_METADATA_HEADER_LEN, TYPE_LAYOUT_METADATA_START_BLOCK,
    };
    use crate::runtime::vm::{
        PackedGranuleDomain, pack_object_granule_id, pack_tmemory_size_logical_id,
    };

    #[test]
    fn recovery_discovers_streams_from_chunk_starts() {
        let region = sample_region_with_two_streams();
        let recovered = recover_region_for_test(&region).unwrap();
        assert_eq!(recovered.streams.len(), 2);
        assert_eq!(recovered.next_stream_id, 3);
    }

    #[test]
    fn recovery_discards_loose_end_without_lp() {
        let region = sample_region_with_trailing_uncommitted_tx();
        let recovered = recover_region_for_test(&region).unwrap();
        assert_eq!(recovered.winners.len(), 1);
        assert_eq!(recovered.winners[0].version, 1);
    }

    #[test]
    fn recovery_picks_highest_version_per_logical_id() {
        let region = sample_region_with_competing_stream_updates();
        let recovered = recover_region_for_test(&region).unwrap();
        assert_eq!(recovered.winners[0].version, 9);
    }

    #[test]
    fn recovery_options_serial_matches_default_recovery() {
        let mut region = VMemoryBlockRegion::new(16).unwrap();
        let type_layouts = TypeLayoutRegistry::default();
        let stream_a = 1;
        let stream_b = 2;
        let stream_a_cursor = region.stream_cursor(stream_a);
        let stream_b_cursor = region.stream_cursor(stream_b);

        append_publication_record(&mut region, stream_a, stream_a_cursor, 1, 0x1000, 1, 11);
        append_publication_record(&mut region, stream_b, stream_b_cursor, 1, 0x1001, 1, 22);
        append_publication_record(&mut region, stream_a, stream_a_cursor, 2, 0x1000, 2, 33);

        let default = recover_region(&region.view(), type_layouts.clone()).unwrap();
        let serial = recover_region_with_options(
            &region.view(),
            type_layouts,
            RecoveryOptions {
                parallelism: RecoveryParallelism::Serial,
            },
        )
        .unwrap();

        assert_eq!(
            default.next_stream_id, serial.next_stream_id,
            "serial recovery next stream id should match default recovery"
        );
        assert_eq!(
            default
                .streams
                .iter()
                .map(|stream| {
                    (
                        stream.stream_id,
                        stream.log_blocks.clone(),
                        stream.data_chunks.clone(),
                    )
                })
                .collect::<Vec<_>>(),
            serial
                .streams
                .iter()
                .map(|stream| {
                    (
                        stream.stream_id,
                        stream.log_blocks.clone(),
                        stream.data_chunks.clone(),
                    )
                })
                .collect::<Vec<_>>(),
            "serial recovery stream discovery should match default recovery"
        );
        assert_eq!(
            default
                .winners
                .iter()
                .map(|winner| (
                    winner.logical_id,
                    winner.version,
                    winner.data_block,
                    winner.data_offset
                ))
                .collect::<Vec<_>>(),
            serial
                .winners
                .iter()
                .map(|winner| (
                    winner.logical_id,
                    winner.version,
                    winner.data_block,
                    winner.data_offset
                ))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            default.object_winners, serial.object_winners,
            "serial recovery object winners should match default recovery"
        );
        assert_eq!(
            default.tmemory_size_winners, serial.tmemory_size_winners,
            "serial recovery tmemory size winners should match default recovery"
        );
        assert_eq!(
            default.root_object_ids, serial.root_object_ids,
            "serial recovery root object ids should match default recovery"
        );
        assert_eq!(
            default.tmemory_undo_rollbacks, serial.tmemory_undo_rollbacks,
            "serial recovery tmemory undo rollbacks should match default recovery"
        );
    }

    #[test]
    fn parallel_stream_replay_matches_serial_recovery() {
        let mut region = VMemoryBlockRegion::new(64).unwrap();
        let type_layouts = TypeLayoutRegistry::default();
        let stream1 = region.stream_cursor(1);
        let stream2 = region.stream_cursor(2);
        let stream3 = region.stream_cursor(3);
        let stream4 = region.stream_cursor(4);
        let stream5 = region.stream_cursor(5);

        append_publication_record(&mut region, 1, stream1, 1, 0x1000, 1, 11);
        append_publication_record(&mut region, 2, stream2, 1, 0x1001, 1, 22);
        append_publication_record(&mut region, 1, stream1, 2, 0x1000, 2, 44);
        append_committed_object_update(
            &mut region,
            3,
            stream3,
            1,
            pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap(),
            1,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            ObjectPayload::Struct(vec![ObjectValue::I32(33)]),
        );
        append_committed_root_update(
            &mut region,
            4,
            stream4,
            1,
            pack_test_granule_id(PackedGranuleDomain::TGlobal, 1),
            1,
            &[Some(41)],
        );
        append_tmemory_undo_record(
            &mut region,
            5,
            stream5,
            1,
            pack_test_granule_id(PackedGranuleDomain::TMemory, 7),
            3,
            &[9, 8, 7, 6],
            false,
        );

        let serial = recover_region_with_options(
            &region.view(),
            type_layouts.clone(),
            RecoveryOptions {
                parallelism: RecoveryParallelism::Serial,
            },
        )
        .unwrap();
        let parallel = recover_region_with_options(
            &region.view(),
            type_layouts,
            RecoveryOptions {
                parallelism: RecoveryParallelism::Workers(2),
            },
        )
        .unwrap();

        assert_eq!(serial.next_stream_id, parallel.next_stream_id);
        assert_eq!(
            serial
                .streams
                .iter()
                .map(|stream| {
                    (
                        stream.stream_id,
                        stream.log_blocks.clone(),
                        stream.data_chunks.clone(),
                    )
                })
                .collect::<Vec<_>>(),
            parallel
                .streams
                .iter()
                .map(|stream| {
                    (
                        stream.stream_id,
                        stream.log_blocks.clone(),
                        stream.data_chunks.clone(),
                    )
                })
                .collect::<Vec<_>>()
        );
        assert_eq!(
            serial
                .winners
                .iter()
                .map(|winner| (
                    winner.logical_id,
                    winner.version,
                    winner.data_block,
                    winner.data_offset
                ))
                .collect::<Vec<_>>(),
            parallel
                .winners
                .iter()
                .map(|winner| (
                    winner.logical_id,
                    winner.version,
                    winner.data_block,
                    winner.data_offset
                ))
                .collect::<Vec<_>>()
        );
        assert_eq!(serial.object_winners, parallel.object_winners);
        assert_eq!(serial.tmemory_size_winners, parallel.tmemory_size_winners);
        assert_eq!(serial.root_object_ids, parallel.root_object_ids);
        assert_eq!(
            serial.tmemory_undo_rollbacks,
            parallel.tmemory_undo_rollbacks
        );
        assert!(
            !parallel.recovery_worker_nodes_for_test().is_empty(),
            "parallel recovery should record worker NUMA-node samples for test diagnostics"
        );
    }

    #[test]
    fn parallel_winner_classification_matches_serial_recovery() {
        let mut region = VMemoryBlockRegion::new(64).unwrap();
        let stream = region.stream_cursor(1);

        append_committed_object_update(
            &mut region,
            1,
            stream,
            1,
            pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap(),
            1,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            ObjectPayload::Struct(vec![ObjectValue::I32(11)]),
        );
        append_committed_object_update(
            &mut region,
            1,
            stream,
            2,
            pack_object_granule_id(PackedGranuleDomain::TStruct, 42).unwrap(),
            2,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            ObjectPayload::Struct(vec![ObjectValue::I32(22)]),
        );
        append_committed_root_update(
            &mut region,
            1,
            stream,
            3,
            pack_test_granule_id(PackedGranuleDomain::TGlobal, 1),
            3,
            &[Some(41)],
        );
        append_committed_root_update(
            &mut region,
            1,
            stream,
            4,
            pack_test_granule_id(PackedGranuleDomain::TTable, 2),
            4,
            &[Some(42), Some(41), None],
        );
        append_committed_tmemory_size_update(&mut region, 1, stream, 5, Some(7), 4, 5, 8);
        append_committed_tmemory_size_update(&mut region, 1, stream, 6, Some(8), 2, 6, 16);

        let discovered = discover_region(&region.view()).unwrap();
        let replays = replay_streams(
            &region.view(),
            &discovered.streams,
            &discovered.data_chunk_index,
            RecoveryOptions {
                parallelism: RecoveryParallelism::Serial,
            },
        )
        .unwrap();
        let mut winners = Vec::new();
        for replay in replays.value {
            winners.extend(replay.winners);
        }
        let winners = reduce_recovery_winners_vec(winners).unwrap();

        assert!(winners.len() >= 6);

        let serial = classify_recovered_winners(
            &region.view(),
            &discovered.data_chunk_index,
            &winners,
            RecoveryOptions {
                parallelism: RecoveryParallelism::Serial,
            },
        )
        .unwrap();
        let serial = serial.value;
        let parallel = classify_recovered_winners(
            &region.view(),
            &discovered.data_chunk_index,
            &winners,
            RecoveryOptions {
                parallelism: RecoveryParallelism::Workers(2),
            },
        )
        .unwrap();
        assert!(
            !parallel.worker_nodes.is_empty(),
            "parallel classification should record worker NUMA-node samples for test diagnostics"
        );
        let parallel = parallel.value;

        assert_eq!(serial.object_winners, parallel.object_winners);
        assert_eq!(serial.root_object_ids, parallel.root_object_ids);
        assert_eq!(serial.tmemory_size_winners, parallel.tmemory_size_winners);

        let recovered_serial = recover_region_with_options(
            &region.view(),
            TypeLayoutRegistry::default(),
            RecoveryOptions {
                parallelism: RecoveryParallelism::Serial,
            },
        )
        .unwrap();
        let recovered_parallel = recover_region_with_options(
            &region.view(),
            TypeLayoutRegistry::default(),
            RecoveryOptions {
                parallelism: RecoveryParallelism::Workers(2),
            },
        )
        .unwrap();

        assert_eq!(
            recovered_serial.object_winners,
            recovered_parallel.object_winners
        );
        assert_eq!(
            recovered_serial.root_object_ids,
            recovered_parallel.root_object_ids
        );
        assert_eq!(
            recovered_serial.tmemory_size_winners,
            recovered_parallel.tmemory_size_winners
        );
    }

    #[test]
    fn recovery_worker_count_respects_serial_and_worker_limits() {
        assert_eq!(
            recovery_worker_count(
                RecoveryOptions {
                    parallelism: RecoveryParallelism::Workers(4),
                },
                0,
            ),
            1
        );
        assert_eq!(
            recovery_worker_count(
                RecoveryOptions {
                    parallelism: RecoveryParallelism::Workers(4),
                },
                1,
            ),
            1
        );
        assert_eq!(
            recovery_worker_count(
                RecoveryOptions {
                    parallelism: RecoveryParallelism::Serial,
                },
                8,
            ),
            1
        );
        assert_eq!(
            recovery_worker_count(
                RecoveryOptions {
                    parallelism: RecoveryParallelism::Workers(0),
                },
                8,
            ),
            1
        );
        assert_eq!(
            recovery_worker_count(
                RecoveryOptions {
                    parallelism: RecoveryParallelism::Workers(2),
                },
                8,
            ),
            2
        );
        assert_eq!(
            recovery_worker_count(
                RecoveryOptions {
                    parallelism: RecoveryParallelism::Workers(64),
                },
                8,
            ),
            8
        );
        assert_eq!(
            recovery_worker_count(
                RecoveryOptions {
                    parallelism: RecoveryParallelism::Workers(64),
                },
                64,
            ),
            8
        );
    }

    #[test]
    fn recovery_partitions_are_non_empty_and_cover_all_items() {
        assert_eq!(
            recovery_partitions(0, 4),
            Vec::<core::ops::Range<usize>>::new()
        );
        assert_eq!(recovery_partitions(1, 4), vec![0..1]);
        assert_eq!(recovery_partitions(4, 0), vec![0..4]);
        assert_eq!(recovery_partitions(4, 1), vec![0..4]);

        let partitions = recovery_partitions(10, 3);
        assert_eq!(partitions, vec![0..4, 4..8, 8..10]);
    }

    #[test]
    fn recovery_rejects_corrupt_non_final_log_entry() {
        let region = sample_region_with_corrupt_non_final_log_entry();
        let err = recover_region_for_test(&region).unwrap_err();
        assert!(err.to_string().contains("corrupt log entry"));
    }

    #[test]
    fn recovery_replays_latest_object_record_per_object_id() {
        let region = sample_region_with_competing_object_updates();
        let recovered = recover_region_for_test(&region).unwrap();
        let objects = recovered.committed_object_winners().unwrap();

        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].object_id, 41);
        assert_eq!(objects[0].version, 9);
        assert_eq!(
            objects[0].kind,
            crate::runtime::transaction::ObjectKind::Struct as u16
        );
    }

    #[test]
    fn recovered_object_winner_maps_record_bytes_from_region() {
        let mut region = VMemoryBlockRegion::new(8).unwrap();
        let stream = region.alloc_stream(7).unwrap();
        let record = crate::runtime::transaction::encode_object_record_for_recovery(
            41,
            3,
            ObjectKind::Struct as u16,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            &crate::runtime::transaction::ObjectPayload::Struct(vec![
                crate::runtime::transaction::ObjectValue::I32(11),
            ]),
        )
        .unwrap();
        let data_record = TMemory::encode_publication_data_record(
            pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap(),
            3,
            PackedGranuleDomain::TStruct as u16,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            &record,
        )
        .unwrap();
        let location = region.append_data_record(stream, &data_record).unwrap();
        let log_block = region.alloc_log_block(7, 0).unwrap();
        let entry = TMemory::publication_log_entry(
            pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap(),
            3,
            14,
            location.data_block,
            location.data_offset,
            region.block_meta(location.data_block).unwrap().generation,
            true,
        )
        .unwrap();
        write_log_entries(&mut region, log_block, &[entry]);

        let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
        let winners = recovered.committed_object_winners().unwrap();
        let mut observed = Vec::new();
        winners[0]
            .with_view_record_bytes(&region.view(), &mut |bytes| {
                observed.extend_from_slice(bytes);
                Ok(())
            })
            .unwrap();

        assert_eq!(observed, record);
    }

    #[test]
    fn recovery_file_backed_tmemory_pages_uses_max_across_legacy_owner_keys() {
        let recovered = RecoveredRegion {
            streams: Vec::new(),
            winners: Vec::new(),
            object_winners: Vec::new(),
            tmemory_size_winners: vec![
                RecoveredTMemorySizeWinner {
                    owner_instance: Some(7),
                    memory_index: 0,
                    version: 1,
                    new_pages: 2,
                },
                RecoveredTMemorySizeWinner {
                    owner_instance: Some(3),
                    memory_index: 0,
                    version: 2,
                    new_pages: 3,
                },
            ],
            type_layouts: TypeLayoutRegistry::default(),
            root_object_ids: Vec::new(),
            tmemory_undo_rollbacks: Vec::new(),
            next_stream_id: 1,
            mapped_region_source: None,
            recovery_worker_nodes_for_test: Vec::new(),
        };

        assert_eq!(
            recovered.committed_file_backed_tmemory_pages().unwrap(),
            Some(3)
        );
    }

    #[test]
    fn reduce_recovery_winners_vec_keeps_highest_versions_and_rejects_conflicts() {
        let logical_id = pack_test_granule_id(PackedGranuleDomain::TMemorySize, 7);
        let mut reduced = reduce_recovery_winners_vec(vec![
            RecoveryWinner {
                logical_id,
                version: 1,
                data_block: 1,
                data_offset: 8,
            },
            RecoveryWinner {
                logical_id,
                version: 3,
                data_block: 2,
                data_offset: 16,
            },
            RecoveryWinner {
                logical_id,
                version: 3,
                data_block: 2,
                data_offset: 16,
            },
        ])
        .unwrap();

        assert_eq!(reduced.len(), 1);
        assert_eq!(reduced.remove(0).version, 3);

        let err = reduce_recovery_winners_vec(vec![
            RecoveryWinner {
                logical_id,
                version: 4,
                data_block: 3,
                data_offset: 24,
            },
            RecoveryWinner {
                logical_id,
                version: 4,
                data_block: 4,
                data_offset: 32,
            },
        ])
        .unwrap_err();
        assert!(err.to_string().contains("duplicate committed version"));
    }

    #[test]
    fn reduce_recovered_object_winners_vec_keeps_highest_versions_and_rejects_conflicts() {
        let mut reduced = reduce_recovered_object_winners_vec(vec![
            recovered_object_winner_for_test(41, 1, 1, 8),
            recovered_object_winner_for_test(41, 3, 2, 16),
            recovered_object_winner_for_test(41, 3, 2, 16),
        ])
        .unwrap();

        assert_eq!(reduced.len(), 1);
        assert_eq!(reduced.remove(0).version, 3);

        let err = reduce_recovered_object_winners_vec(vec![
            recovered_object_winner_for_test(41, 4, 3, 24),
            recovered_object_winner_for_test(41, 4, 4, 32),
        ])
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("duplicate committed object version")
        );
    }

    #[test]
    fn recovery_rejects_duplicate_committed_object_version() {
        let region = sample_region_with_duplicate_object_version();
        let err = recover_region_for_test(&region).unwrap_err();
        assert!(
            err.to_string()
                .contains("duplicate committed object version")
        );
    }

    #[test]
    fn merged_recovered_regions_latest_object_version_across_two_inputs_wins() {
        let input1 = synthetic_object_region_input(
            41,
            1,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            ObjectPayload::Struct(vec![ObjectValue::I32(11)]),
        );
        let input2 = synthetic_object_region_input(
            41,
            3,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            ObjectPayload::Struct(vec![ObjectValue::I32(33)]),
        );

        let merged = RecoveredRegion::merge_region_set(vec![input1, input2]).unwrap();
        let winners = merged.committed_object_winners().unwrap();

        assert_eq!(winners.len(), 1);
        assert_eq!(winners[0].object_id, 41);
        assert_eq!(winners[0].version, 3);
        assert_eq!(winners[0].data_block, 1);
        assert_eq!(winners[0].data_record_offset, BLOCK_SIZE);
    }

    #[test]
    fn merged_recovered_regions_equal_version_conflicting_object_winners_reject() {
        let input1 = synthetic_object_region_input(
            41,
            7,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            ObjectPayload::Struct(vec![ObjectValue::I32(11)]),
        );
        let input2 = synthetic_object_region_input(
            41,
            7,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            ObjectPayload::Struct(vec![ObjectValue::I32(22)]),
        );

        let err = RecoveredRegion::merge_region_set(vec![input1, input2]).unwrap_err();

        assert!(
            err.to_string()
                .contains("duplicate committed object version 7 for object id 41")
        );
    }

    #[test]
    fn merged_recovered_regions_type_layout_id_conflict_rejects() {
        let input1 = synthetic_type_layout_region_input(struct_layout(101));
        let input2 = synthetic_type_layout_region_input(array_layout(101));

        let err = RecoveredRegion::merge_region_set(vec![input1, input2]).unwrap_err();

        assert!(err.to_string().contains("type layout conflict"));
    }

    #[test]
    fn merged_recovered_regions_composite_mapped_source_reads_selected_winner_bytes() {
        let expected_record = encode_object_record_for_test(
            41,
            3,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            &ObjectPayload::Struct(vec![ObjectValue::I32(33)]),
        )
        .unwrap();
        let input1 = synthetic_object_region_input(
            41,
            1,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            ObjectPayload::Struct(vec![ObjectValue::I32(11)]),
        );
        let input2 = synthetic_object_region_input(
            41,
            3,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            ObjectPayload::Struct(vec![ObjectValue::I32(33)]),
        );

        let merged = RecoveredRegion::merge_region_set(vec![input1, input2]).unwrap();
        let mapped_source = merged.cloned_mapped_region_source().unwrap();
        let winner = merged.committed_object_winners().unwrap().remove(0);
        let mut observed = Vec::new();
        winner
            .with_source_record_bytes(mapped_source.as_ref(), &mut |bytes| {
                observed.extend_from_slice(bytes);
                Ok(())
            })
            .unwrap();

        assert_eq!(observed, expected_record);
    }

    #[test]
    fn merged_recovered_regions_composite_mapped_source_rejects_slice_spanning_multiple_inputs() {
        let input1 = synthetic_object_region_input(
            41,
            1,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            ObjectPayload::Struct(vec![ObjectValue::I32(11)]),
        );
        let input2 = synthetic_object_region_input(
            42,
            1,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            ObjectPayload::Struct(vec![ObjectValue::I32(22)]),
        );

        let merged = RecoveredRegion::merge_region_set(vec![input1, input2]).unwrap();
        let mapped_source = merged.cloned_mapped_region_source().unwrap();
        let err = mapped_source
            .with_mapped_slice(BLOCK_SIZE - 1, 2, &mut |_: &[u8]| Ok(()))
            .unwrap_err();

        assert!(err.to_string().contains("spans multiple source regions"));
    }

    #[test]
    fn merged_recovered_regions_reuses_classified_object_winners_without_source_reads() {
        #[derive(Debug)]
        struct PanicOnObjectReadSource;

        impl MappedRegionSource for PanicOnObjectReadSource {
            fn with_mapped_slice(
                &self,
                _offset: usize,
                _len: usize,
                _f: &mut dyn FnMut(&[u8]) -> Result<()>,
            ) -> Result<()> {
                bail!("merge should not re-read classified object payload bytes");
            }
        }

        let logical_id = pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap();
        let input = RecoveredRegionInput {
            recovered: RecoveredRegion {
                streams: Vec::new(),
                winners: vec![RecoveryWinner {
                    logical_id,
                    version: 7,
                    data_block: 0,
                    data_offset: 0,
                }],
                object_winners: vec![RecoveredObjectWinner {
                    object_id: 41,
                    version: 7,
                    kind: ObjectKind::Struct as u16,
                    type_layout_id: TypeLayoutId::DEFAULT_STRUCT.get(),
                    data_block: 0,
                    data_offset: 0,
                    data_record_offset: 0,
                    record_len: 32,
                }],
                tmemory_size_winners: Vec::new(),
                type_layouts: TypeLayoutRegistry::default(),
                root_object_ids: Vec::new(),
                tmemory_undo_rollbacks: Vec::new(),
                next_stream_id: 1,
                mapped_region_source: None,
                recovery_worker_nodes_for_test: Vec::new(),
            },
            mapped_source: Arc::new(PanicOnObjectReadSource),
            mapped_len: BLOCK_SIZE,
        };

        let merged = RecoveredRegion::merge_region_set(vec![input]).unwrap();

        assert_eq!(merged.object_winners.len(), 1);
        assert_eq!(merged.object_winners[0].object_id, 41);
        assert_eq!(merged.object_winners[0].version, 7);
    }

    #[test]
    fn merged_recovered_regions_root_and_tmemory_size_merge_respects_latest_version() {
        let input1 = synthetic_root_and_tmemory_region_input(
            1,
            Some(41),
            1,
            2,
            vec![9001],
            vec![RecoveredTMemorySizeWinner {
                owner_instance: Some(7),
                memory_index: 4,
                version: 99,
                new_pages: 99,
            }],
        );
        let input2 = synthetic_root_and_tmemory_region_input(
            2,
            Some(42),
            2,
            7,
            vec![9002],
            vec![RecoveredTMemorySizeWinner {
                owner_instance: Some(7),
                memory_index: 4,
                version: 100,
                new_pages: 100,
            }],
        );

        let merged = RecoveredRegion::merge_region_set(vec![input1, input2]).unwrap();

        assert_eq!(merged.root_object_ids, vec![42]);
        assert_eq!(
            merged.tmemory_size_winners,
            vec![RecoveredTMemorySizeWinner {
                owner_instance: Some(7),
                memory_index: 4,
                version: 2,
                new_pages: 7,
            }]
        );
    }

    #[test]
    fn recovery_keeps_unreachable_object_record_with_missing_type_layout_metadata() {
        let region = sample_region_with_missing_object_type_layout_metadata();
        let recovered = recover_region_for_test(&region).unwrap();
        let objects = recovered.committed_object_winners().unwrap();

        assert!(recovered.root_object_ids.is_empty());
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].object_id, 41);
        assert_eq!(objects[0].version, 1);
        assert_eq!(objects[0].kind, ObjectKind::Struct as u16);
        assert_eq!(objects[0].type_layout_id, 101);
    }

    #[test]
    fn recovery_keeps_unreachable_object_record_kind_layout_mismatch() {
        let region = sample_region_with_object_kind_layout_mismatch();
        let recovered = recover_region_for_test(&region).unwrap();
        let objects = recovered.committed_object_winners().unwrap();

        assert!(recovered.root_object_ids.is_empty());
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].object_id, 41);
        assert_eq!(objects[0].version, 1);
        assert_eq!(objects[0].kind, ObjectKind::Array as u16);
        assert_eq!(objects[0].type_layout_id, 101);
    }

    #[test]
    fn recovery_rejects_corrupt_in_memory_type_layout_metadata() {
        let region = sample_region_with_corrupt_type_layout_metadata();
        let err = recover_region_for_test(&region).unwrap_err();

        assert!(err.to_string().contains("unknown persistent type kind"));
    }

    #[test]
    fn recovery_accepts_struct_object_with_matching_struct_layout() {
        let layout = struct_layout(101);
        let region = sample_region_with_matching_struct_layout(layout.clone());
        let recovered = recover_region_for_test(&region).unwrap();
        let objects = recovered.committed_object_winners().unwrap();

        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].object_id, 41);
        assert_eq!(objects[0].type_layout_id, layout.id().get());
        assert!(recovered.type_layouts.contains(layout.id()));
    }

    #[test]
    fn recovery_accepts_array_object_with_matching_array_layout() {
        let layout = array_layout(102);
        let region = sample_region_with_matching_array_layout(layout.clone());
        let recovered = recover_region_for_test(&region).unwrap();
        let objects = recovered.committed_object_winners().unwrap();

        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].object_id, 42);
        assert_eq!(objects[0].type_layout_id, layout.id().get());
        assert!(recovered.type_layouts.contains(layout.id()));
    }

    #[test]
    fn recovery_rebuilds_persistent_object_root_from_tglobal() {
        let region = sample_region_with_object_rooted_by_global();
        let recovered = recover_region_for_test(&region).unwrap();

        assert_eq!(recovered.root_object_ids, vec![41]);
    }

    #[test]
    fn recovery_rebuilds_persistent_object_roots_from_ttable() {
        let region = sample_region_with_object_rooted_by_table();
        let recovered = recover_region_for_test(&region).unwrap();

        assert_eq!(recovered.root_object_ids, vec![41, 42]);
    }

    #[test]
    fn recovery_selects_latest_committed_tglobal_root_version() {
        let region = sample_region_with_rewritten_global_root();
        let recovered = recover_region_for_test(&region).unwrap();

        assert_eq!(recovered.root_object_ids, vec![42]);
    }

    #[test]
    fn recovery_ignores_loose_end_ttable_root_update() {
        let region = sample_region_with_loose_end_table_root_update();
        let recovered = recover_region_for_test(&region).unwrap();

        assert_eq!(recovered.root_object_ids, vec![41]);
    }

    #[test]
    fn recovery_replays_tmemory_undo_for_loose_end_transaction() {
        let region = sample_region_with_loose_end_tmemory_undo();
        let recovered = recover_region_for_test(&region).unwrap();

        assert_eq!(recovered.winners.len(), 0);
        assert_eq!(recovered.tmemory_undo_rollbacks.len(), 1);
        assert_eq!(
            recovered.tmemory_undo_rollbacks[0].logical_id,
            pack_test_granule_id(PackedGranuleDomain::TMemory, 7)
        );
        assert_eq!(
            recovered.tmemory_undo_rollbacks[0].old_granule_bytes,
            vec![9, 8, 7, 6]
        );
    }

    #[test]
    fn recovery_skips_stale_generation_committed_entry_before_payload_decode() {
        let region = sample_region_with_stale_generation_committed_entry();
        let recovered = recover_region_for_test(&region).unwrap();

        assert!(recovered.winners.is_empty());
        assert!(recovered.object_winners.is_empty());
    }

    #[test]
    fn recovery_skips_stale_generation_loose_end_tmemory_undo_before_payload_decode() {
        let region = sample_region_with_stale_generation_loose_end_tmemory_undo();
        let recovered = recover_region_for_test(&region).unwrap();

        assert_eq!(recovered.winners.len(), 0);
        assert_eq!(recovered.tmemory_undo_rollbacks.len(), 0);
    }

    #[test]
    fn recovery_ignores_tmemory_undo_for_committed_transaction() {
        let region = sample_region_with_committed_tmemory_undo();
        let recovered = recover_region_for_test(&region).unwrap();

        assert_eq!(recovered.winners.len(), 0);
        assert_eq!(recovered.tmemory_undo_rollbacks.len(), 0);
    }

    #[test]
    fn model_recovery_accepts_idempotent_lp_duplicate_pointer() {
        let region = sample_region_with_duplicate_lp_pointer();
        let recovered = recover_region_for_test(&region).unwrap();
        let objects = recovered.committed_object_winners().unwrap();

        assert_eq!(recovered.winners.len(), 1);
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].object_id, 41);
        assert_eq!(objects[0].version, 9);
    }

    #[test]
    fn model_recovery_rejects_corrupt_log_entry_crc() {
        let region = sample_region_with_corrupt_non_final_log_entry();
        let err = recover_region_for_test(&region).unwrap_err();

        assert!(err.to_string().contains("corrupt log entry"));
    }

    #[test]
    fn model_recovery_rejects_committed_entry_role_mismatch() {
        let region = sample_region_with_committed_entry_role_mismatch();
        let err = recover_region_for_test(&region).unwrap_err();

        assert!(err.to_string().contains("non-undo role"));
    }

    #[test]
    fn model_recovery_rejects_object_publication_data_role_mismatch() {
        let region = sample_region_with_object_publication_data_role_mismatch();
        let err = recover_region_for_test(&region).unwrap_err();

        assert!(err.to_string().contains("non-publication role"));
    }

    #[test]
    fn model_recovery_rejects_tmemory_size_publication_logical_id_mismatch() {
        let (region, winner) =
            sample_region_with_tmemory_size_publication_header_mismatch(|header| {
                header.logical_id = pack_tmemory_size_logical_id(Some(8), 5).unwrap();
            });
        let discovered = discover_region(&region.view()).unwrap();
        let err =
            classify_tmemory_size_winner(&region.view(), &discovered.data_chunk_index, &winner)
                .unwrap_err();

        assert!(
            err.to_string()
                .contains("recovered tmemory size logical id does not match log winner")
        );
    }

    #[test]
    fn model_recovery_rejects_tmemory_size_publication_version_mismatch() {
        let (region, winner) =
            sample_region_with_tmemory_size_publication_header_mismatch(|header| {
                header.version += 1;
            });
        let discovered = discover_region(&region.view()).unwrap();
        let err =
            classify_tmemory_size_winner(&region.view(), &discovered.data_chunk_index, &winner)
                .unwrap_err();

        assert!(
            err.to_string()
                .contains("recovered tmemory size version does not match log winner")
        );
    }

    #[test]
    fn model_recovery_rejects_tmemory_size_publication_kind_mismatch() {
        let (region, winner) =
            sample_region_with_tmemory_size_publication_header_mismatch(|header| {
                header.kind = PackedGranuleDomain::TMemory as u16;
            });
        let discovered = discover_region(&region.view()).unwrap();
        let err =
            classify_tmemory_size_winner(&region.view(), &discovered.data_chunk_index, &winner)
                .unwrap_err();

        assert!(
            err.to_string()
                .contains("recovered tmemory size kind does not match log winner")
        );
    }

    #[test]
    fn model_recovery_rejects_object_publication_outer_type_layout_id_mismatch() {
        let region = sample_region_with_object_publication_outer_type_layout_id_mismatch();
        let err = recover_region_for_test(&region).unwrap_err();

        assert!(
            err.to_string()
                .contains("outer type layout id does not match object record")
        );
    }

    #[test]
    fn model_recovery_rejects_object_publication_outer_domain_kind_mismatch() {
        let region = sample_region_with_object_publication_outer_domain_kind_mismatch();
        let err = recover_region_for_test(&region).unwrap_err();

        assert!(
            err.to_string()
                .contains("outer kind does not match object record kind")
        );
    }

    #[test]
    fn model_recovery_rejects_publication_pointer_outside_data_chunk() {
        let region = sample_region_with_publication_pointer_outside_data_chunk();
        let err = recover_region_for_test(&region).unwrap_err();

        assert!(err.to_string().contains("data chunk"));
    }

    #[test]
    fn model_recovery_accepts_publication_pointer_in_later_block_of_multi_block_chunk() {
        let region = sample_region_with_multiblock_publication_pointer_in_later_block();
        let recovered = recover_region_for_test(&region).unwrap();

        assert_eq!(recovered.winners.len(), 1);
        assert_eq!(recovered.winners[0].logical_id, 0x3000);
        assert_eq!(recovered.winners[0].version, 5);
    }

    #[test]
    fn model_recovery_rejects_publication_payload_crossing_multi_block_chunk_tail() {
        let region = sample_region_with_multiblock_publication_payload_crossing_tail();
        let err = recover_region_for_test(&region).unwrap_err();

        assert!(err.to_string().contains("extends beyond data chunk tail"));
    }

    #[test]
    fn model_recovery_rejects_publication_pointer_into_multi_block_chunk_header() {
        let region = sample_region_with_multiblock_publication_pointer_into_header();
        let err = recover_region_for_test(&region).unwrap_err();

        assert!(err.to_string().contains("points into data chunk header"));
    }

    fn sample_region_with_two_streams() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream1 = region.alloc_stream(1).unwrap();
        let stream2 = region.alloc_stream(2).unwrap();
        append_committed_update(&mut region, 1, stream1, 0, 0x1000, 1, 11);
        append_committed_update(&mut region, 2, stream2, 0, 0x2000, 1, 22);
        region
    }

    fn sample_region_with_trailing_uncommitted_tx() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        append_committed_update(&mut region, 1, stream, 0, 0x1000, 1, 11);
        append_loose_end_update(&mut region, 1, stream, 1, 0x1000, 2, 22);
        region
    }

    fn sample_region_with_competing_stream_updates() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream1 = region.alloc_stream(1).unwrap();
        let stream2 = region.alloc_stream(2).unwrap();
        append_committed_update(&mut region, 1, stream1, 0, 0x1000, 7, 11);
        append_committed_update(&mut region, 2, stream2, 0, 0x1000, 9, 22);
        region
    }

    fn sample_region_with_corrupt_non_final_log_entry() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();

        let first = append_publication_record(&mut region, 1, stream, 0, 0x1000, 1, 11);
        let second = append_publication_record(&mut region, 1, stream, 0, 0x1001, 1, 22);

        let mut ordinary =
            TxLogEntry::new(0x1000, 1, 1 << 1, first.1.data_block, first.1.data_offset);
        ordinary.seal_crc32();

        let mut final_lp = TxLogEntry::new(
            0x1001,
            1,
            (1 << 1) | 1,
            second.1.data_block,
            second.1.data_offset,
        );
        final_lp.seal_crc32();

        write_log_entries(&mut region, first.0, &[ordinary, final_lp]);
        corrupt_log_entry_data_block(&mut region, first.0, 0);
        region
    }

    fn sample_region_with_competing_object_updates() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream1 = region.alloc_stream(1).unwrap();
        let stream2 = region.alloc_stream(2).unwrap();
        region
            .append_type_layout_metadata(&struct_layout(11))
            .unwrap();
        region
            .append_type_layout_metadata(&struct_layout(22))
            .unwrap();
        let logical_id = pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap();
        append_committed_object_update(
            &mut region,
            1,
            stream1,
            0,
            logical_id,
            7,
            11,
            ObjectPayload::Struct(vec![ObjectValue::I32(7)]),
        );
        append_committed_object_update(
            &mut region,
            2,
            stream2,
            0,
            logical_id,
            9,
            22,
            ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        );
        region
    }

    fn sample_region_with_duplicate_object_version() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream1 = region.alloc_stream(1).unwrap();
        let stream2 = region.alloc_stream(2).unwrap();
        region
            .append_type_layout_metadata(&struct_layout(11))
            .unwrap();
        region
            .append_type_layout_metadata(&struct_layout(22))
            .unwrap();
        let logical_id = pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap();
        append_committed_object_update(
            &mut region,
            1,
            stream1,
            0,
            logical_id,
            9,
            11,
            ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        );
        append_committed_object_update(
            &mut region,
            2,
            stream2,
            0,
            logical_id,
            9,
            22,
            ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        );
        region
    }

    fn sample_region_with_missing_object_type_layout_metadata() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        append_committed_object_update(
            &mut region,
            1,
            stream,
            0,
            pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap(),
            1,
            101,
            ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        );
        region
    }

    fn sample_region_with_object_kind_layout_mismatch() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        region
            .append_type_layout_metadata(&struct_layout(101))
            .unwrap();
        append_committed_object_update(
            &mut region,
            1,
            stream,
            0,
            pack_object_granule_id(PackedGranuleDomain::TArray, 41).unwrap(),
            1,
            101,
            ObjectPayload::Array(vec![ObjectValue::I32(9)]),
        );
        region
    }

    fn sample_region_with_matching_struct_layout(
        layout: PersistentTypeLayout,
    ) -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        let type_layout_id = layout.id().get();
        region.append_type_layout_metadata(&layout).unwrap();
        append_committed_object_update(
            &mut region,
            1,
            stream,
            0,
            pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap(),
            1,
            type_layout_id,
            ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        );
        region
    }

    fn sample_region_with_matching_array_layout(
        layout: PersistentTypeLayout,
    ) -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        let type_layout_id = layout.id().get();
        region.append_type_layout_metadata(&layout).unwrap();
        append_committed_object_update(
            &mut region,
            1,
            stream,
            0,
            pack_object_granule_id(PackedGranuleDomain::TArray, 42).unwrap(),
            1,
            type_layout_id,
            ObjectPayload::Array(vec![ObjectValue::I32(11)]),
        );
        region
    }

    fn sample_region_with_corrupt_type_layout_metadata() -> VMemoryBlockRegion {
        let layout = struct_layout(101);
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        region.append_type_layout_metadata(&layout).unwrap();
        let corrupt_offset = usize::try_from(TYPE_LAYOUT_METADATA_START_BLOCK).unwrap()
            * BLOCK_SIZE
            + TYPE_LAYOUT_METADATA_HEADER_LEN
            + 12;
        region
            .write(corrupt_offset, &0xffff_u16.to_le_bytes())
            .unwrap();
        region
    }

    fn sample_region_with_object_rooted_by_global() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        append_committed_root_update(
            &mut region,
            1,
            stream,
            0,
            pack_test_granule_id(PackedGranuleDomain::TGlobal, 1),
            1,
            &[Some(41)],
        );
        region
    }

    fn sample_region_with_object_rooted_by_table() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        append_committed_root_update(
            &mut region,
            1,
            stream,
            0,
            pack_test_granule_id(PackedGranuleDomain::TTable, 1),
            1,
            &[None, Some(42), Some(41), Some(41)],
        );
        region
    }

    fn sample_region_with_rewritten_global_root() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        let logical_id = pack_test_granule_id(PackedGranuleDomain::TGlobal, 1);
        append_committed_root_update(&mut region, 1, stream, 0, logical_id, 1, &[Some(41)]);
        append_committed_root_update(&mut region, 1, stream, 1, logical_id, 2, &[Some(42)]);
        region
    }

    fn sample_region_with_loose_end_table_root_update() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let committed_stream = region.alloc_stream(1).unwrap();
        let loose_stream = region.alloc_stream(2).unwrap();
        let logical_id = pack_test_granule_id(PackedGranuleDomain::TTable, 1);
        append_committed_root_update(
            &mut region,
            1,
            committed_stream,
            0,
            logical_id,
            1,
            &[Some(41)],
        );
        append_loose_end_root_update(&mut region, 2, loose_stream, 0, logical_id, 2, &[Some(42)]);
        region
    }

    fn sample_region_with_loose_end_tmemory_undo() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        append_tmemory_undo_record(
            &mut region,
            1,
            stream,
            0,
            pack_test_granule_id(PackedGranuleDomain::TMemory, 7),
            3,
            &[9, 8, 7, 6],
            false,
        );
        region
    }

    fn sample_region_with_stale_generation_loose_end_tmemory_undo() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        let (_, location) = append_tmemory_undo_record(
            &mut region,
            1,
            stream,
            0,
            pack_test_granule_id(PackedGranuleDomain::TMemory, 7),
            3,
            &[9, 8, 7, 6],
            false,
        );
        region
            .bump_block_generation_for_test(location.data_block)
            .unwrap();
        rewrite_data_record_header(&mut region, location, |header| {
            header.role = 0xa5a5;
        });
        region
    }

    fn sample_region_with_committed_tmemory_undo() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        append_tmemory_undo_record(
            &mut region,
            1,
            stream,
            0,
            pack_test_granule_id(PackedGranuleDomain::TMemory, 7),
            3,
            &[9, 8, 7, 6],
            true,
        );
        region
    }

    fn sample_region_with_stale_generation_committed_entry() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        region
            .append_type_layout_metadata(&struct_layout(22))
            .unwrap();
        let logical_id = pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap();
        let (_, location) = append_committed_object_update_raw(
            &mut region,
            1,
            stream,
            0,
            logical_id,
            9,
            22,
            ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        );
        region
            .bump_block_generation_for_test(location.data_block)
            .unwrap();
        rewrite_data_record_header(&mut region, location, |header| {
            header.role = 0xa5a5;
        });
        region
    }

    fn sample_region_with_duplicate_lp_pointer() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        region
            .append_type_layout_metadata(&struct_layout(22))
            .unwrap();
        let logical_id = pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap();
        let (log_block, location) = append_committed_object_update_raw(
            &mut region,
            1,
            stream,
            0,
            logical_id,
            9,
            22,
            ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        );
        let entry = TMemory::publication_log_entry(
            logical_id,
            9,
            1 << 1,
            location.data_block,
            location.data_offset,
            0,
            true,
        )
        .unwrap();
        write_log_entries(&mut region, log_block, &[entry, entry]);
        region
    }

    fn sample_region_with_committed_entry_role_mismatch() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        let logical_id = pack_test_granule_id(PackedGranuleDomain::TMemory, 7);
        let (_, location) = append_tmemory_undo_record(
            &mut region,
            1,
            stream,
            0,
            logical_id,
            3,
            &[9, 8, 7, 6],
            true,
        );
        rewrite_data_record_header(&mut region, location, |header| {
            header.set_role(TxDataRecordRole::TObjectPub);
        });
        region
    }

    fn sample_region_with_object_publication_data_role_mismatch() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        region
            .append_type_layout_metadata(&struct_layout(22))
            .unwrap();
        let logical_id = pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap();
        let (_, location) = append_committed_object_update_raw(
            &mut region,
            1,
            stream,
            0,
            logical_id,
            9,
            22,
            ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        );
        rewrite_data_record_header(&mut region, location, |header| {
            header.set_role(TxDataRecordRole::TMemoryUndo);
        });
        region
    }

    fn sample_region_with_tmemory_size_publication_header_mismatch(
        update: impl FnOnce(&mut TxDataRecordHeader),
    ) -> (VMemoryBlockRegion, RecoveryWinner) {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        let logical_id = pack_tmemory_size_logical_id(Some(7), 4).unwrap();
        let payload = 2u64.to_le_bytes();
        let record = TMemory::encode_publication_data_record(
            logical_id,
            9,
            PackedGranuleDomain::TMemorySize as u16,
            0,
            &payload,
        )
        .unwrap();
        let location = region.append_data_record(stream, &record).unwrap();
        let log_block = region.alloc_log_block(1, 0).unwrap();
        let entry = TMemory::publication_log_entry(
            logical_id,
            9,
            1 << 1,
            location.data_block,
            location.data_offset,
            0,
            true,
        )
        .unwrap();
        write_log_entries(&mut region, log_block, &[entry]);
        rewrite_data_record_header(&mut region, location, update);
        (
            region,
            RecoveryWinner {
                logical_id,
                version: 9,
                data_block: location.data_block,
                data_offset: location.data_offset,
            },
        )
    }

    fn sample_region_with_publication_pointer_outside_data_chunk() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        region
            .append_type_layout_metadata(&struct_layout(22))
            .unwrap();
        let logical_id = pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap();
        let (log_block, _) = append_committed_object_update_raw(
            &mut region,
            1,
            stream,
            0,
            logical_id,
            9,
            22,
            ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        );
        let stray_block = region.alloc_log_block(2, 0).unwrap();
        rewrite_log_entry(&mut region, log_block, 0, |entry| {
            entry.data_block = stray_block;
            entry.data_offset = 0;
        });
        region
            .write_block_meta_for_test(
                stray_block,
                BlockMeta::active(BlockKind::ObjectData, 0, 2, stray_block, 1),
            )
            .unwrap();
        region
    }

    fn sample_region_with_object_publication_outer_type_layout_id_mismatch() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        region
            .append_type_layout_metadata(&struct_layout(22))
            .unwrap();
        region
            .append_type_layout_metadata(&struct_layout(23))
            .unwrap();
        let logical_id = pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap();
        let (_, location) = append_committed_object_update_raw(
            &mut region,
            1,
            stream,
            0,
            logical_id,
            9,
            22,
            ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        );
        rewrite_data_record_header(&mut region, location, |header| {
            header.type_info = 23;
        });
        region
    }

    fn sample_region_with_object_publication_outer_domain_kind_mismatch() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        region
            .append_type_layout_metadata(&struct_layout(22))
            .unwrap();
        let logical_id = pack_object_granule_id(PackedGranuleDomain::TArray, 41).unwrap();
        let _ = append_committed_object_update_raw(
            &mut region,
            1,
            stream,
            0,
            logical_id,
            9,
            22,
            ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        );
        region
    }

    fn sample_region_with_multiblock_publication_pointer_in_later_block() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        append_committed_multiblock_update(&mut region, 1, stream, 0, 0x3000, 5, 0x5a);
        region
    }

    fn sample_region_with_multiblock_publication_payload_crossing_tail() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        let (_, location) =
            append_committed_multiblock_update(&mut region, 1, stream, 0, 0x3000, 5, 0x5a);
        rewrite_data_record_header(&mut region, location, |header| {
            header.payload_len += 1;
        });
        region
    }

    fn sample_region_with_multiblock_publication_pointer_into_header() -> VMemoryBlockRegion {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(1).unwrap();
        let (log_block, location) =
            append_committed_multiblock_update(&mut region, 1, stream, 0, 0x3000, 5, 0x5a);
        rewrite_log_entry(&mut region, log_block, 0, |entry| {
            entry.data_block = location.chunk_start_block;
            entry.data_offset = 0;
        });
        region
    }

    fn append_committed_root_update(
        region: &mut VMemoryBlockRegion,
        stream_id: u32,
        stream: StreamCursor,
        block_seq: u32,
        logical_id: u64,
        version: u32,
        object_ids: &[Option<u64>],
    ) {
        let domain = packed_granule_domain(logical_id).unwrap();
        let payload = encode_root_object_refs(object_ids);
        let record = TMemory::encode_publication_data_record(
            logical_id,
            version,
            domain as u16,
            0,
            &payload,
        )
        .unwrap();
        let location = region.append_data_record(stream, &record).unwrap();
        let log_block = region.alloc_log_block(stream_id, block_seq).unwrap();
        let entry = TMemory::publication_log_entry(
            logical_id,
            version,
            stream_id << 1,
            location.data_block,
            location.data_offset,
            0,
            true,
        )
        .unwrap();
        write_log_entries(region, log_block, &[entry]);
    }

    fn append_committed_tmemory_size_update(
        region: &mut VMemoryBlockRegion,
        stream_id: u32,
        stream: StreamCursor,
        block_seq: u32,
        owner_instance: Option<u32>,
        memory_index: u32,
        version: u32,
        new_pages: u64,
    ) {
        let logical_id = pack_tmemory_size_logical_id(owner_instance, memory_index).unwrap();
        let payload = new_pages.to_le_bytes();
        let record = TMemory::encode_publication_data_record(
            logical_id,
            version,
            PackedGranuleDomain::TMemorySize as u16,
            0,
            &payload,
        )
        .unwrap();
        let location = region.append_data_record(stream, &record).unwrap();
        let log_block = region.alloc_log_block(stream_id, block_seq).unwrap();
        let entry = TMemory::publication_log_entry(
            logical_id,
            version,
            stream_id << 1,
            location.data_block,
            location.data_offset,
            0,
            true,
        )
        .unwrap();
        write_log_entries(region, log_block, &[entry]);
    }

    fn append_loose_end_root_update(
        region: &mut VMemoryBlockRegion,
        stream_id: u32,
        stream: StreamCursor,
        block_seq: u32,
        logical_id: u64,
        version: u32,
        object_ids: &[Option<u64>],
    ) {
        let domain = packed_granule_domain(logical_id).unwrap();
        let payload = encode_root_object_refs(object_ids);
        let record = TMemory::encode_publication_data_record(
            logical_id,
            version,
            domain as u16,
            0,
            &payload,
        )
        .unwrap();
        let location = region.append_data_record(stream, &record).unwrap();
        let log_block = region.alloc_log_block(stream_id, block_seq).unwrap();
        let entry = TMemory::publication_log_entry(
            logical_id,
            version,
            stream_id << 1,
            location.data_block,
            location.data_offset,
            0,
            false,
        )
        .unwrap();
        write_log_entries(region, log_block, &[entry]);
    }

    fn append_tmemory_undo_record(
        region: &mut VMemoryBlockRegion,
        stream_id: u32,
        stream: StreamCursor,
        block_seq: u32,
        logical_id: u64,
        version: u32,
        old_granule_bytes: &[u8],
        is_final_lp: bool,
    ) -> (u32, DataRecordLocation) {
        let record = TMemory::encode_granule_undo_data_record(
            logical_id,
            version,
            PackedGranuleDomain::TMemory as u16,
            0,
            old_granule_bytes,
        )
        .unwrap();
        let location = region.append_data_record(stream, &record).unwrap();
        let log_block = region.alloc_log_block(stream_id, block_seq).unwrap();
        let tx_meta = if is_final_lp {
            (stream_id << 1) | 1
        } else {
            stream_id << 1
        };
        let mut entry = TxLogEntry::new(
            logical_id,
            version,
            tx_meta,
            location.data_block,
            location.data_offset,
        );
        entry.set_role(TxLogEntryRole::TMemoryUndo);
        entry.seal_crc32();
        write_log_entries(region, log_block, &[entry]);
        (log_block, location)
    }

    fn encode_root_object_refs(object_ids: &[Option<u64>]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for object_id in object_ids {
            let raw = PersistentObjectRefRaw::from_optional_object_index(*object_id)
                .unwrap()
                .as_raw();
            bytes.extend_from_slice(&raw.to_le_bytes());
        }
        bytes
    }

    fn pack_test_granule_id(domain: PackedGranuleDomain, payload: u64) -> u64 {
        ((domain as u64) << 60) | payload
    }

    fn struct_layout(raw_id: u32) -> PersistentTypeLayout {
        PersistentTypeLayout::Struct {
            id: TypeLayoutId::new(raw_id).unwrap(),
            fingerprint: 0x5354_5255_4354_0000 | u64::from(raw_id),
            body_size: 8,
            fields: vec![StructTraceField {
                field_index: 0,
                field_offset: 0,
                value_size: 4,
                kind: TraceSlotKind::Scalar,
            }],
        }
    }

    fn array_layout(raw_id: u32) -> PersistentTypeLayout {
        PersistentTypeLayout::Array {
            id: TypeLayoutId::new(raw_id).unwrap(),
            fingerprint: 0x4152_5241_5900_0000 | u64::from(raw_id),
            element_size: 4,
            element_kind: TraceSlotKind::Scalar,
        }
    }

    fn append_committed_object_update(
        region: &mut VMemoryBlockRegion,
        stream_id: u32,
        stream: StreamCursor,
        block_seq: u32,
        logical_id: u64,
        version: u32,
        type_layout_id: u32,
        payload: ObjectPayload,
    ) {
        let _ = append_committed_object_update_raw(
            region,
            stream_id,
            stream,
            block_seq,
            logical_id,
            version,
            type_layout_id,
            payload,
        );
    }

    fn append_committed_object_update_raw(
        region: &mut VMemoryBlockRegion,
        stream_id: u32,
        stream: StreamCursor,
        block_seq: u32,
        logical_id: u64,
        version: u32,
        type_layout_id: u32,
        payload: ObjectPayload,
    ) -> (u32, DataRecordLocation) {
        let (domain, object_id) = unpack_object_granule_id(logical_id).unwrap();
        let object_record =
            encode_object_record_for_test(object_id, version, type_layout_id, &payload).unwrap();
        let publication = TMemory::encode_publication_data_record(
            logical_id,
            version,
            domain as u16,
            type_layout_id,
            &object_record,
        )
        .unwrap();
        let location = region.append_data_record(stream, &publication).unwrap();
        let log_block = region.alloc_log_block(stream_id, block_seq).unwrap();
        let entry = TMemory::publication_log_entry(
            logical_id,
            version,
            stream_id << 1,
            location.data_block,
            location.data_offset,
            0,
            true,
        )
        .unwrap();
        write_log_entries(region, log_block, &[entry]);
        (log_block, location)
    }

    fn append_committed_update(
        region: &mut VMemoryBlockRegion,
        stream_id: u32,
        stream: StreamCursor,
        block_seq: u32,
        logical_id: u64,
        version: u32,
        fill: u8,
    ) {
        let (log_block, location) = append_publication_record(
            region, stream_id, stream, block_seq, logical_id, version, fill,
        );
        let entry = TMemory::publication_log_entry(
            logical_id,
            version,
            stream_id << 1,
            location.data_block,
            location.data_offset,
            0,
            true,
        )
        .unwrap();
        write_log_entries(region, log_block, &[entry]);
    }

    fn append_committed_multiblock_update(
        region: &mut VMemoryBlockRegion,
        stream_id: u32,
        stream: StreamCursor,
        block_seq: u32,
        logical_id: u64,
        version: u32,
        fill: u8,
    ) -> (u32, DataRecordLocation) {
        let filler = TMemory::encode_publication_data_record(
            0x2000,
            1,
            PackedGranuleDomain::TMemory as u16,
            0,
            &vec![
                0xa5;
                BLOCK_SIZE - size_of::<DataChunkHeader>() + 1 - size_of::<TxDataRecordHeader>()
            ],
        )
        .unwrap();
        let filler_location = region.append_data_record(stream, &filler).unwrap();
        let (log_block, location) = append_publication_record(
            region, stream_id, stream, block_seq, logical_id, version, fill,
        );
        let entry = TMemory::publication_log_entry(
            logical_id,
            version,
            stream_id << 1,
            location.data_block,
            location.data_offset,
            0,
            true,
        )
        .unwrap();
        write_log_entries(region, log_block, &[entry]);

        assert_eq!(
            location.chunk_start_block,
            filler_location.chunk_start_block
        );
        assert!(location.data_block > location.chunk_start_block);

        (log_block, location)
    }

    fn append_loose_end_update(
        region: &mut VMemoryBlockRegion,
        stream_id: u32,
        stream: StreamCursor,
        block_seq: u32,
        logical_id: u64,
        version: u32,
        fill: u8,
    ) {
        let (log_block, location) = append_publication_record(
            region, stream_id, stream, block_seq, logical_id, version, fill,
        );
        let mut entry = TxLogEntry::new(
            logical_id,
            version,
            stream_id << 1,
            location.data_block,
            location.data_offset,
        );
        entry.seal_crc32();
        write_log_entries(region, log_block, &[entry]);
    }

    fn append_publication_record(
        region: &mut VMemoryBlockRegion,
        stream_id: u32,
        stream: StreamCursor,
        block_seq: u32,
        logical_id: u64,
        version: u32,
        fill: u8,
    ) -> (u32, DataRecordLocation) {
        let record = TMemory::encode_publication_data_record(
            logical_id,
            version,
            1,
            0,
            &[fill, fill, fill, fill],
        )
        .unwrap();
        let location = region.append_data_record(stream, &record).unwrap();
        let log_block = region.alloc_log_block(stream_id, block_seq).unwrap();
        (log_block, location)
    }

    fn write_log_entries(
        region: &mut VMemoryBlockRegion,
        start_block: u32,
        entries: &[TxLogEntry],
    ) {
        let mut header = region.log_block_header(start_block).unwrap();
        header.entry_count = u32::try_from(entries.len()).unwrap();
        let block_offset = usize::try_from(start_block).unwrap() * BLOCK_SIZE;
        region.write(block_offset, &header.as_bytes()).unwrap();
        let mut offset = block_offset + size_of::<LogBlockHeader>();
        for entry in entries {
            region.write(offset, &encode_tx_log_entry(*entry)).unwrap();
            offset += size_of::<TxLogEntry>();
        }
    }

    fn encode_tx_log_entry(entry: TxLogEntry) -> [u8; 32] {
        let mut bytes = [0u8; 32];
        bytes[0..8].copy_from_slice(&entry.logical_id.to_le_bytes());
        bytes[8..12].copy_from_slice(&entry.version.to_le_bytes());
        bytes[12..16].copy_from_slice(&entry.tx_meta.to_le_bytes());
        bytes[16..20].copy_from_slice(&entry.data_block.to_le_bytes());
        bytes[20..24].copy_from_slice(&entry.data_offset.to_le_bytes());
        bytes[24..28].copy_from_slice(&entry.crc32.to_le_bytes());
        bytes[28..32].copy_from_slice(&entry.entry_meta.to_le_bytes());
        bytes
    }

    fn corrupt_log_entry_data_block(
        region: &mut VMemoryBlockRegion,
        start_block: u32,
        entry_index: usize,
    ) {
        let entry_offset = usize::try_from(start_block).unwrap() * BLOCK_SIZE
            + size_of::<LogBlockHeader>()
            + entry_index * size_of::<TxLogEntry>();
        let field_offset = entry_offset + 16;
        let mut bytes = region.read(field_offset, 4).unwrap();
        bytes[0] ^= 0x01;
        region.write(field_offset, &bytes).unwrap();
    }

    fn rewrite_log_entry(
        region: &mut VMemoryBlockRegion,
        start_block: u32,
        entry_index: usize,
        update: impl FnOnce(&mut TxLogEntry),
    ) {
        let entry_offset = usize::try_from(start_block).unwrap() * BLOCK_SIZE
            + size_of::<LogBlockHeader>()
            + entry_index * size_of::<TxLogEntry>();
        let bytes = region.read(entry_offset, size_of::<TxLogEntry>()).unwrap();
        let mut entry = TxLogEntry {
            logical_id: u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
            version: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            tx_meta: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            data_block: u32::from_le_bytes(bytes[16..20].try_into().unwrap()),
            data_offset: u32::from_le_bytes(bytes[20..24].try_into().unwrap()),
            crc32: u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            entry_meta: u32::from_le_bytes(bytes[28..32].try_into().unwrap()),
        };
        update(&mut entry);
        entry.seal_crc32();
        region
            .write(entry_offset, &encode_tx_log_entry(entry))
            .unwrap();
    }

    fn rewrite_data_record_header(
        region: &mut VMemoryBlockRegion,
        location: DataRecordLocation,
        update: impl FnOnce(&mut TxDataRecordHeader),
    ) {
        let record_offset = usize::try_from(location.data_block).unwrap() * BLOCK_SIZE
            + usize::try_from(location.data_offset).unwrap();
        let bytes = region
            .read(record_offset, size_of::<TxDataRecordHeader>())
            .unwrap();
        let mut header = TxDataRecordHeader::from_bytes(bytes).unwrap();
        update(&mut header);
        region.write(record_offset, &header.as_bytes()).unwrap();
    }

    fn recovered_object_winner_for_test(
        object_id: u64,
        version: u32,
        data_block: u32,
        data_offset: u32,
    ) -> RecoveredObjectWinner {
        RecoveredObjectWinner {
            object_id,
            version,
            kind: ObjectKind::Struct as u16,
            type_layout_id: TypeLayoutId::DEFAULT_STRUCT.get(),
            data_block,
            data_offset,
            data_record_offset: data_record_offset_for_location(data_block, data_offset).unwrap(),
            record_len: 0,
        }
    }

    fn synthetic_object_region_input(
        object_id: u64,
        version: u32,
        type_layout_id: u32,
        payload: ObjectPayload,
    ) -> RecoveredRegionInput {
        let source =
            crate::runtime::vm::block_region::new_synthetic_recovered_winner_source_for_test();
        let record =
            encode_object_record_for_test(object_id, version, type_layout_id, &payload).unwrap();
        let winner = synthetic_object_winner(
            &source,
            object_id,
            version,
            object_kind_for_payload(&payload) as u16,
            type_layout_id,
            &record,
        );
        RecoveredRegionInput {
            recovered: RecoveredRegion {
                streams: Vec::new(),
                winners: Vec::new(),
                object_winners: vec![winner],
                tmemory_size_winners: Vec::new(),
                type_layouts: TypeLayoutRegistry::default(),
                root_object_ids: Vec::new(),
                tmemory_undo_rollbacks: Vec::new(),
                next_stream_id: 1,
                mapped_region_source: None,
                recovery_worker_nodes_for_test: Vec::new(),
            },
            mapped_source:
                crate::runtime::vm::block_region::synthetic_recovered_winner_source_for_test(
                    &source,
                ),
            mapped_len: BLOCK_SIZE,
        }
    }

    fn synthetic_type_layout_region_input(layout: PersistentTypeLayout) -> RecoveredRegionInput {
        let source =
            crate::runtime::vm::block_region::new_synthetic_recovered_winner_source_for_test();
        let mut type_layouts = TypeLayoutRegistry::default();
        type_layouts.insert(layout).unwrap();
        RecoveredRegionInput {
            recovered: RecoveredRegion {
                streams: Vec::new(),
                winners: Vec::new(),
                object_winners: Vec::new(),
                tmemory_size_winners: Vec::new(),
                type_layouts,
                root_object_ids: Vec::new(),
                tmemory_undo_rollbacks: Vec::new(),
                next_stream_id: 1,
                mapped_region_source: None,
                recovery_worker_nodes_for_test: Vec::new(),
            },
            mapped_source:
                crate::runtime::vm::block_region::synthetic_recovered_winner_source_for_test(
                    &source,
                ),
            mapped_len: BLOCK_SIZE,
        }
    }

    fn synthetic_root_and_tmemory_region_input(
        root_version: u32,
        root: Option<u64>,
        tmemory_size_version: u32,
        tmemory_pages: u64,
        stale_root_object_ids: Vec<u64>,
        stale_tmemory_size_winners: Vec<RecoveredTMemorySizeWinner>,
    ) -> RecoveredRegionInput {
        let source =
            crate::runtime::vm::block_region::new_synthetic_recovered_winner_source_for_test();
        let root_logical_id = pack_test_granule_id(PackedGranuleDomain::TGlobal, 1);
        let tmemory_logical_id = pack_tmemory_size_logical_id(Some(7), 4).unwrap();
        let root_winner = synthetic_publication_winner(
            &source,
            root_logical_id,
            root_version,
            PackedGranuleDomain::TGlobal as u16,
            0,
            &encode_root_object_refs(&[root]),
        );
        let tmemory_size_winner = synthetic_publication_winner(
            &source,
            tmemory_logical_id,
            tmemory_size_version,
            PackedGranuleDomain::TMemorySize as u16,
            0,
            &tmemory_pages.to_le_bytes(),
        );
        RecoveredRegionInput {
            recovered: RecoveredRegion {
                streams: Vec::new(),
                winners: vec![root_winner, tmemory_size_winner],
                object_winners: Vec::new(),
                tmemory_size_winners: stale_tmemory_size_winners,
                type_layouts: TypeLayoutRegistry::default(),
                root_object_ids: stale_root_object_ids,
                tmemory_undo_rollbacks: Vec::new(),
                next_stream_id: 1,
                mapped_region_source: None,
                recovery_worker_nodes_for_test: Vec::new(),
            },
            mapped_source:
                crate::runtime::vm::block_region::synthetic_recovered_winner_source_for_test(
                    &source,
                ),
            mapped_len: BLOCK_SIZE,
        }
    }

    fn synthetic_publication_winner(
        source: &crate::runtime::vm::block_region::SyntheticRecoveredWinnerSourceHandle,
        logical_id: u64,
        version: u32,
        kind: u16,
        type_info: u32,
        payload: &[u8],
    ) -> RecoveryWinner {
        let data_record =
            TMemory::encode_publication_data_record(logical_id, version, kind, type_info, payload)
                .unwrap();
        let offset =
            crate::runtime::vm::block_region::register_synthetic_recovered_winner_data_record_for_test(
                source,
                &data_record,
            );
        RecoveryWinner {
            logical_id,
            version,
            data_block: u32::try_from(offset / BLOCK_SIZE).unwrap(),
            data_offset: u32::try_from(offset % BLOCK_SIZE).unwrap(),
        }
    }

    fn synthetic_object_winner(
        source: &crate::runtime::vm::block_region::SyntheticRecoveredWinnerSourceHandle,
        object_id: u64,
        version: u32,
        kind: u16,
        type_layout_id: u32,
        record: &[u8],
    ) -> RecoveredObjectWinner {
        let domain = match kind {
            value if value == ObjectKind::Struct as u16 => PackedGranuleDomain::TStruct,
            value if value == ObjectKind::Array as u16 => PackedGranuleDomain::TArray,
            _ => unreachable!("unsupported object kind {kind}"),
        };
        let logical_id = pack_object_granule_id(domain, object_id).unwrap();
        let data_record = TMemory::encode_publication_data_record(
            logical_id,
            version,
            domain as u16,
            type_layout_id,
            record,
        )
        .unwrap();
        let offset =
            crate::runtime::vm::block_region::register_synthetic_recovered_winner_data_record_for_test(
                source,
                &data_record,
            );
        RecoveredObjectWinner {
            object_id,
            version,
            kind,
            type_layout_id,
            data_block: u32::try_from(offset / BLOCK_SIZE).unwrap(),
            data_offset: u32::try_from(offset % BLOCK_SIZE).unwrap(),
            data_record_offset: offset,
            record_len: u64::try_from(record.len()).unwrap(),
        }
    }

    fn object_kind_for_payload(payload: &ObjectPayload) -> ObjectKind {
        match payload {
            ObjectPayload::Struct(_) => ObjectKind::Struct,
            ObjectPayload::Array(_) => ObjectKind::Array,
        }
    }
}
