//! Scan committed application records and GC evidence to rebuild resident state.
//! Durable object-directory checkpoints are unsupported and rejected before replay.
//! Winner reduction uses resident metadata with no configured cap or spill files.
//! Missing required committed source data is corruption, never evidence of death.

use super::block_region::MappedGcReadBackend;
use super::block_region::{BLOCK_SIZE, BlockRegionBackendView, MappedRegionSource};
use super::durable_log::{BlockKind, RecoveredGcRecord};
use super::{
    DATA_CHUNK_MAGIC, DataChunkHeader, LOG_BLOCK_MAGIC, PackedGranuleDomain, TxDataRecordHeader,
    TxDataRecordRole, TxLogEntry, TxLogEntryRole, packed_granule_domain, unpack_object_granule_id,
    unpack_tmemory_size_logical_id,
};
use crate::prelude::*;
#[cfg(test)]
use crate::runtime::transaction::PersistentObjectRefRaw;
use crate::runtime::transaction::addressing::{
    Addressing, ReferenceAddressing, SELECTED_IS_OFFSET, SelectedAddressing,
};
use crate::runtime::transaction::{
    GcPageRef, ObjectKind, TxObjectHeader,
    type_layout::{TypeLayoutId, TypeLayoutRegistry},
};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use alloc::vec::Vec;

#[cfg(test)]
use super::block_region::{StreamCursor, VMemoryBlockRegion};
#[cfg(test)]
use super::{DataRecordLocation, LogBlockHeader, TMemory};
use core::mem::size_of;

pub(crate) mod certificates;
pub(crate) mod closed_cuts;
pub(crate) mod committed_scan;
pub(crate) mod control;
pub(crate) mod control_activation;
pub(crate) mod copy_origins;
pub(crate) mod final_capture;
pub(crate) mod manifests;
pub(crate) mod nonobject_metadata;
pub(crate) mod object_metadata;
#[cfg(test)]
mod paged_tests;
pub(crate) mod relocations;
pub(crate) mod resident_winners;
pub(crate) mod retained;
#[cfg(test)]
mod retained_tests;
#[cfg(test)]
mod scan_oracle_tests;
#[cfg(test)]
mod selection_tests;
pub(crate) mod undo_recovery;
pub(crate) mod winner_index;
use undo_recovery::UndoMetadata;

#[derive(Debug)]
pub(crate) struct RecoveredStream {
    pub(crate) stream_id: u32,
    pub(crate) log_blocks: Vec<u32>,
    pub(crate) data_chunks: Vec<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RecoveryWinner {
    pub(crate) logical_id: u64,
    pub(crate) version: u32,
    pub(crate) data_block: u32,
    pub(crate) data_offset: u32,
}

#[derive(Debug)]
pub(crate) struct RecoveredRegion {
    pub(crate) selected_control: Option<Arc<control::semantic::ValidatedControlBundle>>,
    control_object_allocation_floor: u64,
    undo_metadata: UndoMetadata,
    pub(crate) application_frontier: BTreeMap<u32, u64>,
    /// Scoped sealed totals whose permanently forgotten stream names no longer
    /// appear in application_frontier. This never fabricates a stream identity.
    pub(crate) forgotten_application_commits: u64,
    pub(crate) gc_records: Vec<RecoveredGcRecord>,
    /// Latest addressed snapshot; leaf pages remain in storage, read on demand.
    pub(crate) gc_manifest: Option<GcPageRef>,
    pub(crate) streams: Vec<RecoveredStream>,
    pub(crate) winners: Vec<RecoveryWinner>,
    pub(crate) object_metadata: object_metadata::RecoveredObjectMetadata,
    nonobject_metadata: nonobject_metadata::NonobjectMetadata,
    nonobject_sources: BTreeMap<u32, MappedGcReadBackend>,
    pub(crate) tmemory_size_winners: Vec<RecoveredTMemorySizeWinner>,
    pub(crate) type_layouts: TypeLayoutRegistry,
    pub(crate) root_object_ids: Vec<u64>,
    /// Decoded committed roots, including explicit empty replacements.
    pub(crate) root_winners: Vec<RecoveredRootWinner>,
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

/// The mapped source of a recovered region set: each region's source placed
/// at its byte base in one concatenated offset space, so the merged
/// `RecoveredRegion`'s winner offsets resolve to the right region. Implements
/// `MappedRegionSource`.
///
/// **Selected by:** recovery, not configuration. `RecoveredRegion::merge_region_set`
/// builds one when a region set is recovered (`MultiRegionDurableLogBackend`
/// recovery, control-cohort activation), and the retained snapshot builds one
/// when a retained view spans more than one region (a single region keeps its
/// own source).
///
/// **Compared with siblings:** `FileBackedMapping` is one physical backing
/// with a native identity; this adapter has no backing of its own. It
/// translates `with_mapped_slice`, `pin_immutable_range` and
/// `storage_coordination_key_for_range` to the one segment that holds the
/// range and refuses a range spanning two. It does not override
/// `storage_coordination_key`, `backing_lifetime_pin` or the forwarding-cell
/// members, so they take the trait defaults (refuse, or `None`/`false`) and
/// whole-backing callers fall back; `RecordBytesSource` serves one record
/// from memory instead.
///
/// **State:** immutable after construction: the segments in byte order and
/// the total length. Segments are contiguous: each starts where the previous
/// ends.
///
/// **Hot path:** each call scans the segments linearly, then pays the
/// segment source's cost (for a file or DAX segment, its mapped borrow).
/// Recovery and retained-view reads, not per transaction.
///
/// Manual: M04 4.4 (Backend selection: dispatch).
#[derive(Debug)]
pub(crate) struct CompositeMappedRegionSource {
    /// One segment per region, in region order: byte base, mapped length,
    /// and the region's own source.
    segments: Vec<CompositeMappedRegionSegment>,
    /// Sum of the segments' lengths: the bound of every request.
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
    root_winners: Vec<RecoveredRootWinner>,
    tmemory_size_winners: Vec<RecoveredTMemorySizeWinner>,
    root_object_ids: Vec<u64>,
}

#[derive(Debug)]
enum RecoveredWinnerClassification {
    TMemorySize(RecoveredTMemorySizeWinner),
    Roots(RecoveredRootWinner),
    Ignored,
}

/// A root publication's value, independent of its former data location.
/// Construction follows winner/provenance validation; this is not commit proof.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecoveredRootWinner {
    pub(crate) logical_id: u64,
    pub(crate) version: u32,
    pub(crate) roots: Vec<u64>,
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
    /// Committed nonobject candidates with absent/stale backing remain in
    /// version reduction. A selected missing candidate is corruption.
    missing_publications: Vec<RecoveryWinner>,
    application_commits: u64,
    gc_records: Vec<RecoveredGcRecord>,
    winners: Vec<RecoveryWinner>,
    loose_undo_entries: Vec<TxLogEntry>,
    committed_undo_entries: Vec<TxLogEntry>,
    /// Redo after-images of committed transactions (Redo logging).
    committed_redo_entries: Vec<TxLogEntry>,
    /// Redo after-images of uncommitted transactions: never replayed, but
    /// their versions still bound the restart version floor.
    loose_redo_entries: Vec<TxLogEntry>,
}

#[derive(Debug, Default)]
struct DiscoveredStreamParts {
    log_blocks: Vec<(u32, u32)>,
    data_chunks: Vec<(u32, u32)>,
}

#[derive(Debug)]
struct DataChunkIndex;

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
    /// Delegates to the one segment holding the range, at the local offset;
    /// a range crossing a segment end is an error.
    fn pin_immutable_range(
        &self,
        offset: usize,
        len: usize,
    ) -> Result<Option<super::block_region::ImmutableMappedRange>> {
        let end = offset
            .checked_add(len)
            .context("composite immutable range overflow")?;
        ensure!(
            end <= self.total_len,
            "composite immutable range out of bounds"
        );
        for segment in &self.segments {
            let segment_end = segment.byte_end()?;
            if offset < segment.byte_base || offset >= segment_end {
                continue;
            }
            ensure!(
                end <= segment_end,
                "composite immutable range spans multiple source regions"
            );
            // The child retains its actual physical backing and local offset.
            // This adapter grants no payload immutability or retirement rights;
            // callers must still authenticate and protect the returned range.
            return segment
                .source
                .pin_immutable_range(offset - segment.byte_base, len);
        }
        bail!("composite immutable range out of bounds")
    }

    /// The holding segment's key and its local offset; a range crossing a
    /// segment end is an error, not `None`.
    fn storage_coordination_key_for_range(
        &self,
        offset: usize,
        len: usize,
    ) -> Result<Option<(super::block_region::StorageCoordinationKey, usize)>> {
        let end = offset
            .checked_add(len)
            .context("composite mapped region backing range overflow")?;
        ensure!(
            end <= self.total_len,
            "composite mapped region backing range out of bounds"
        );
        for segment in &self.segments {
            let segment_end = segment.byte_end()?;
            if offset < segment.byte_base || offset >= segment_end {
                continue;
            }
            ensure!(
                end <= segment_end,
                "composite mapped region backing range spans multiple source regions"
            );
            return segment
                .source
                .storage_coordination_key_for_range(offset - segment.byte_base, len);
        }
        bail!("composite mapped region backing range out of bounds");
    }

    /// Routes to the one segment holding the range; a zero-length request
    /// calls `f` with an empty slice without touching a segment.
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
    recover_region_with_region_index(region, type_layouts, options, 0)
}

/// Metadata scan for one explicitly scoped region; object bodies are deferred.
pub(crate) fn recover_region_with_region_index(
    region: &BlockRegionBackendView<'_>,
    type_layouts: TypeLayoutRegistry,
    options: RecoveryOptions,
    region_index: u32,
) -> Result<RecoveredRegion> {
    recover_region_inner(region, type_layouts, options, region_index, false)
}

/// A region-set part retains every root/size publication identity. No local
/// root/size body is selected before the other regions participate in the join.
pub(crate) fn recover_region_part(
    region: &BlockRegionBackendView<'_>,
    type_layouts: TypeLayoutRegistry,
    options: RecoveryOptions,
    region_index: u32,
) -> Result<RecoveredRegion> {
    recover_region_inner(region, type_layouts, options, region_index, true)
}

fn recover_region_inner(
    region: &BlockRegionBackendView<'_>,
    type_layouts: TypeLayoutRegistry,
    options: RecoveryOptions,
    region_index: u32,
    defer_nonobjects: bool,
) -> Result<RecoveredRegion> {
    if !defer_nonobjects && region_index == 0 && region.mapped_region_source().is_some() {
        let reader = crate::runtime::transaction::persist::GcPageReader::from_region_view(region)?;
        if let Some(activated) = control_activation::recover_selected(
            &reader,
            0,
            &[control_activation::ControlRegionRecoveryInput {
                type_layouts: type_layouts.clone(),
                options,
            }],
        )? {
            return Ok(activated.into_parts().0);
        }
    }
    let discovered = discover_region(region)?;
    ensure!(
        !discovered
            .streams
            .iter()
            .any(|stream| (stream.stream_id & 0x3fff_ffff) == closed_cuts::REMOVED_DIRECTORY_STREAM),
        "unsupported durable object-directory storage format"
    );
    let gc_manifest = if discovered
        .streams
        .iter()
        .any(|s| s.stream_id == crate::runtime::transaction::PAGED_GC_STREAM)
    {
        let mut scan = manifests::LatestManifestCursor::default();
        while !scan.step(region, 0, 64)? {}
        scan.latest()
    } else {
        None
    };
    let mut nonobject_metadata = nonobject_metadata::NonobjectMetadata::new();
    nonobject_metadata.scan_untrimmed_streams(region, region_index, &discovered.streams)?;
    let mut nonobject_sources = BTreeMap::new();
    if region.mapped_region_source().is_some() {
        nonobject_sources.insert(region_index, MappedGcReadBackend::from_view(region)?);
    }
    let mut gc_records = Vec::new();
    let mut application_frontier = BTreeMap::new();
    let mut undo_metadata = UndoMetadata::default();

    let builder = std::sync::Mutex::new(resident_winners::ResidentWinnerBuilder::new());
    let (replays, relocations) = replay_streams_with_sink(
        region,
        &discovered.streams,
        &discovered.data_chunk_index,
        options,
        Some(&builder),
        region_index,
    )?;
    let winners = builder
        .into_inner()
        .map_err(|_| format_err!("recovery winner builder mutex poisoned"))?
        .finish()?;
    let object_metadata = object_metadata::RecoveredObjectMetadata::from_region(
        region,
        region_index,
        relocations.candidates().collect(),
    )?;
    object_metadata.validate_global_origins()?;
    #[cfg(test)]
    let recovery_worker_nodes_for_test = replays.worker_nodes;
    let selected: BTreeMap<_, _> = winners.iter().map(|w| (w.logical_id, w)).collect();
    for (stream, replay) in discovered.streams.iter().zip(replays.value) {
        for missing in replay.missing_publications {
            ensure!(
                selected
                    .get(&missing.logical_id)
                    .is_none_or(|winner| **winner != missing),
                "selected committed nonobject publication data generation or block kind mismatch"
            );
        }
        if replay.application_commits > 0 {
            application_frontier.insert(stream.stream_id, replay.application_commits);
        }
        gc_records.extend(replay.gc_records);
        for entry in replay.loose_undo_entries {
            undo_metadata.note_pending(region_index, entry);
        }
        for entry in replay.committed_undo_entries {
            undo_metadata.note_committed(region_index, entry);
        }
        for entry in replay.loose_redo_entries {
            undo_metadata.note_redo_pending(entry);
        }
        for entry in replay.committed_redo_entries {
            undo_metadata.note_redo_committed(region_index, entry);
        }
    }
    validate_gc_record_identities(&gc_records)?;
    let facts = if defer_nonobjects {
        nonobject_metadata::NonobjectFacts::default()
    } else {
        nonobject_metadata
            .selected()?
            .materialize_region(region, region_index)?
    };
    let classified = classify_nonobject_facts(facts);
    let tmemory_undo_rollbacks = if defer_nonobjects {
        Vec::new()
    } else {
        let mut repairs = undo_metadata.materialize_region(region, region_index)?;
        let replays = undo_metadata.materialize_redo_region(region, region_index)?;
        merge_redo_replays(&mut repairs, replays)?;
        repairs
    };

    Ok(RecoveredRegion {
        selected_control: None,
        control_object_allocation_floor: 0,
        undo_metadata,
        application_frontier,
        forgotten_application_commits: 0,
        gc_records,
        gc_manifest,
        next_stream_id: discovered
            .streams
            .iter()
            .map(|stream| stream.stream_id)
            .filter(|stream| closed_cuts::is_application_log_stream(*stream))
            .max()
            .unwrap_or(0)
            + 1,
        streams: discovered.streams,
        winners,
        object_metadata,
        nonobject_metadata,
        nonobject_sources,
        tmemory_size_winners: classified.tmemory_size_winners,
        type_layouts,
        root_object_ids: classified.root_object_ids,
        root_winners: classified.root_winners,
        tmemory_undo_rollbacks,
        mapped_region_source: region.mapped_region_source(),
        #[cfg(test)]
        recovery_worker_nodes_for_test,
    })
}

fn validate_gc_record_identities(records: &[RecoveredGcRecord]) -> Result<()> {
    let mut identities = BTreeSet::new();
    for record in records {
        ensure!(
            identities.insert((record.epoch, record.sequence)),
            "duplicate committed GC record"
        );
    }
    Ok(())
}

pub(crate) fn committed_metadata_locations(
    region: &BlockRegionBackendView<'_>,
) -> Result<BTreeSet<(u32, u32)>> {
    let discovered = discover_region(region)?;
    let mut metadata = Vec::new();
    let replays = replay_streams(
        region,
        &discovered.streams,
        &discovered.data_chunk_index,
        RecoveryOptions {
            parallelism: RecoveryParallelism::Serial,
        },
    )?;
    for replay in replays.value {
        metadata.extend(replay.winners.into_iter().filter(|winner| {
            !matches!(
                packed_granule_domain(winner.logical_id),
                Ok(PackedGranuleDomain::TStruct | PackedGranuleDomain::TArray)
            )
        }));
    }
    Ok(reduce_recovery_winners_vec(metadata)?
        .into_iter()
        .map(|winner| (winner.data_block, winner.data_offset))
        .collect())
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

fn adjust_recovered_region_offsets(recovered: &mut RecoveredRegion, block_base: u32) -> Result<()> {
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

fn classify_nonobject_facts(
    facts: nonobject_metadata::NonobjectFacts,
) -> RecoveredClassifiedWinners {
    let root_winners: Vec<_> = facts
        .roots
        .into_iter()
        .map(|root| RecoveredRootWinner {
            logical_id: root.logical_id,
            version: root.version,
            roots: root.roots,
        })
        .collect();
    let mut root_object_ids: Vec<_> = root_winners
        .iter()
        .flat_map(|root| root.roots.iter().copied())
        .collect();
    root_object_ids.sort_unstable();
    root_object_ids.dedup();
    RecoveredClassifiedWinners {
        root_winners,
        root_object_ids,
        tmemory_size_winners: facts.sizes,
    }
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
                let roots = classify_root_object_ids_from_source(source, winner, domain)?;
                classified.root_object_ids.extend_from_slice(&roots);
                classified.root_winners.push(RecoveredRootWinner {
                    logical_id: winner.logical_id,
                    version: winner.version,
                    roots,
                });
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
    replay_streams_with_sink(region, streams, data_chunk_index, options, None, 0)
        .map(|(replays, _)| replays)
}

fn replay_streams_with_sink(
    region: &BlockRegionBackendView<'_>,
    streams: &[RecoveredStream],
    data_chunk_index: &DataChunkIndex,
    options: RecoveryOptions,
    winner_sink: Option<&std::sync::Mutex<resident_winners::ResidentWinnerBuilder>>,
    region_index: u32,
) -> Result<(
    RecoveryPhaseResult<Vec<StreamReplay>>,
    relocations::RelocationIndex,
)> {
    let relocations = relocations::recover_relocations(region, region_index)?;
    let worker_count = recovery_worker_count(options, streams.len());
    let result = if worker_count == 1 {
        RecoveryPhaseResult {
            value: streams
                .iter()
                .map(|stream| {
                    replay_stream(region, stream, data_chunk_index, &relocations, winner_sink)
                })
                .collect::<Result<Vec<_>>>()?,
            #[cfg(test)]
            worker_nodes: Vec::new(),
        }
    } else {
        replay_streams_parallel(
            region,
            streams,
            data_chunk_index,
            worker_count,
            &relocations,
            winner_sink,
        )?
    };
    relocations.validate_origins()?;
    Ok((result, relocations))
}

fn replay_streams_parallel(
    region: &BlockRegionBackendView<'_>,
    streams: &[RecoveredStream],
    data_chunk_index: &DataChunkIndex,
    worker_count: usize,
    relocations: &relocations::RelocationIndex,
    winner_sink: Option<&std::sync::Mutex<resident_winners::ResidentWinnerBuilder>>,
) -> Result<RecoveryPhaseResult<Vec<StreamReplay>>> {
    let phase = std::thread::scope(
        |scope| -> Result<RecoveryPhaseResult<Vec<(usize, StreamReplay)>>> {
            let mut handles = Vec::new();
            for range in recovery_partitions(streams.len(), worker_count) {
                #[cfg(test)]
                let observation = crate::runtime::transaction::recovery_measurement::token();
                handles.push(scope.spawn(
                    move || -> Result<RecoveryWorkerBatch<Vec<(usize, StreamReplay)>>> {
                        #[cfg(test)]
                        let _observation = observation.enter();
                        let mut out = Vec::new();
                        for index in range {
                            out.push((
                                index,
                                replay_stream(
                                    region,
                                    &streams[index],
                                    data_chunk_index,
                                    relocations,
                                    winner_sink,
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
        let mut bindings = Vec::new();
        for winner in &self.root_winners {
            let domain = packed_granule_domain(winner.logical_id)?;
            ensure!(
                domain != PackedGranuleDomain::TTable,
                "checked module reopen does not support persistent tables"
            );
            ensure!(
                domain == PackedGranuleDomain::TGlobal && winner.roots.len() <= 1,
                "invalid decoded global root publication"
            );
            let root = winner
                .roots
                .first()
                .copied()
                .map(|object_index| crate::runtime::transaction::ObjectId { object_index });
            bindings.push((winner.logical_id, root));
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
        let mut gc_records = Vec::new();
        let mut gc_manifest = None;
        let mut application_frontier = BTreeMap::<u32, u64>::new();
        let mut forgotten_application_commits = 0u64;
        let mut winners = Vec::new();
        let mut object_metadata = object_metadata::RecoveredObjectMetadata::default();
        let mut nonobject_parts = Vec::new();
        let mut nonobject_sources = BTreeMap::new();
        let mut type_layouts = TypeLayoutRegistry::default();
        let mut tmemory_undo_rollbacks = Vec::new();
        let mut next_stream_id = 0u32;
        let mut selected_control: Option<Arc<control::semantic::ValidatedControlBundle>> = None;
        let mut control_object_allocation_floor = 0;
        let mut undo_metadata = UndoMetadata::default();
        let mut undo_block_bases = BTreeMap::new();
        #[cfg(test)]
        let mut recovery_worker_nodes_for_test = Vec::new();

        for (region_index, mut input) in inputs.into_iter().enumerate() {
            forgotten_application_commits = forgotten_application_commits
                .checked_add(input.recovered.forgotten_application_commits)
                .context("merged forgotten application commit count overflow")?;
            undo_block_bases.insert(u32::try_from(region_index)?, block_base);
            undo_metadata.append(core::mem::take(&mut input.recovered.undo_metadata));
            if let Some(selected) = input.recovered.selected_control.take() {
                ensure!(
                    selected_control
                        .as_ref()
                        .is_none_or(|old| old.id() == selected.id()),
                    "regional recovery parts have different selected control authority"
                );
                selected_control = Some(selected);
            }
            control_object_allocation_floor = control_object_allocation_floor
                .max(input.recovered.control_object_allocation_floor);
            ensure!(
                input.mapped_len % BLOCK_SIZE == 0,
                "recovered region mapped length must be block-aligned"
            );
            let block_count = input.mapped_len / BLOCK_SIZE;
            let block_count =
                u32::try_from(block_count).context("recovered region block count overflow")?;

            object_metadata.append_region_set(
                core::mem::take(&mut input.recovered.object_metadata),
                u32::try_from(region_index)?,
                byte_base,
            )?;
            nonobject_parts.push(core::mem::take(&mut input.recovered.nonobject_metadata));
            for (source_region, backend) in core::mem::take(&mut input.recovered.nonobject_sources)
            {
                ensure!(
                    source_region == u32::try_from(region_index)?,
                    "nonobject source region index mismatch"
                );
                ensure!(
                    nonobject_sources.insert(source_region, backend).is_none(),
                    "duplicate nonobject source region"
                );
            }
            adjust_recovered_region_offsets(&mut input.recovered, block_base)?;
            if let Some(mut reference) = input.recovered.gc_manifest {
                // Addressed refs remain region-local; composite byte offsets
                // apply only to the resident application winner vectors.
                reference.region = u32::try_from(region_index)?;
                manifests::select_latest_ref(&mut gc_manifest, reference)?;
            }
            #[cfg(test)]
            recovery_worker_nodes_for_test.extend(
                input
                    .recovered
                    .recovery_worker_nodes_for_test
                    .iter()
                    .copied(),
            );
            winners.extend(input.recovered.winners);
            gc_records.extend(input.recovered.gc_records);
            for (stream_id, commits) in input.recovered.application_frontier {
                let total = application_frontier.entry(stream_id).or_default();
                *total = total
                    .checked_add(commits)
                    .context("merged application frontier count overflow")?;
            }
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
        object_metadata.validate_global_origins()?;
        let winners = reduce_recovery_winners_vec(winners)?;
        validate_gc_record_identities(&gc_records)?;
        let mut nonobject_metadata = nonobject_metadata::NonobjectMetadata::new();
        for part in nonobject_parts {
            nonobject_metadata.append(part)?;
        }
        let facts = nonobject_metadata
            .selected()?
            .materialize_backends(&nonobject_sources)?;
        let classified = classify_nonobject_facts(facts);
        tmemory_undo_rollbacks.retain(|r| undo_metadata.is_required(r.logical_id, r.version));
        tmemory_undo_rollbacks
            .extend(undo_metadata.materialize_backends(&nonobject_sources, &undo_block_bases)?);
        let replays =
            undo_metadata.materialize_redo_backends(&nonobject_sources, &undo_block_bases)?;
        merge_redo_replays(&mut tmemory_undo_rollbacks, replays)?;

        Ok(RecoveredRegion {
            selected_control,
            control_object_allocation_floor,
            undo_metadata,
            application_frontier,
            forgotten_application_commits,
            gc_records,
            gc_manifest,
            streams,
            winners,
            object_metadata,
            nonobject_metadata,
            nonobject_sources,
            tmemory_size_winners: classified.tmemory_size_winners,
            type_layouts,
            root_object_ids: classified.root_object_ids,
            root_winners: classified.root_winners,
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
        self.materialize_reachable_objects()
    }

    /// Validate and trace only selected objects reached from recovered roots.
    /// No candidate disappears before this operation can diagnose a missing root.
    pub(crate) fn materialize_reachable_objects(&self) -> Result<Vec<RecoveredObjectWinner>> {
        self.materialize_reachable_objects_with_roots(&[])
    }

    /// Add dependencies of a validated unfinished GC snapshot. They supplement
    /// current durable roots, never replace them. The caller first validates
    /// snapshot coverage and the unchanged application frontier under admission.
    pub(crate) fn materialize_reachable_objects_with_roots(
        &self,
        required_gc_roots: &[u64],
    ) -> Result<Vec<RecoveredObjectWinner>> {
        let mut roots = self.root_object_ids.clone();
        roots.extend_from_slice(required_gc_roots);
        self.object_metadata.materialize_reachable(
            &self.type_layouts,
            &roots,
            self.mapped_region_source(),
        )
    }

    /// Selected records of dead-candidate identities whose bodies are still
    /// present; grants no liveness or retirement proof.
    pub(crate) fn materialize_present_selected_object_records(
        &self,
        ids: &[u64],
    ) -> Result<Vec<RecoveredObjectWinner>> {
        self.object_metadata.materialize_present_selected_records(ids)
    }

    /// Identities of every selected committed object record, rooted or not.
    /// Grants no liveness; callers classify them with their own evidence.
    pub(crate) fn selected_object_identities(&self) -> Result<Vec<u64>> {
        self.object_metadata.selected_identities()
    }

    /// Materialize only explicitly requested current records, without tracing
    /// references or applying durable-root selection. This is for callers with
    /// their own checked GC selection; it grants no liveness or retirement proof.
    pub(crate) fn materialize_selected_object_records(
        &self,
        ids: &[u64],
    ) -> Result<Vec<RecoveredObjectWinner>> {
        self.object_metadata.materialize_selected_records(ids)
    }

    /// Storage-parser tests may explicitly validate unrooted selected records.
    /// Production admission always calls `materialize_reachable_objects`.
    #[cfg(test)]
    pub(crate) fn materialize_objects_for_diagnostics(
        &self,
        view: &BlockRegionBackendView<'_>,
    ) -> Result<Vec<RecoveredObjectWinner>> {
        self.object_metadata.materialize_for_diagnostics(view)
    }

    pub(crate) fn committed_object_floors(&self) -> Result<(u64, BTreeMap<u64, u32>)> {
        let (frontier, versions) = self.object_metadata.committed_floors()?;
        Ok((frontier.max(self.control_object_allocation_floor), versions))
    }

    pub(crate) fn total_application_commits(&self) -> Result<u64> {
        self.application_frontier.values().try_fold(
            self.forgotten_application_commits,
            |total, count| {
                total
                    .checked_add(*count)
                    .context("recovered application commit count overflow")
            },
        )
    }

    pub(crate) fn selected_control(&self) -> Option<&control::semantic::ValidatedControlBundle> {
        self.selected_control.as_deref()
    }

    pub(crate) fn cloned_selected_control(
        &self,
    ) -> Option<Arc<control::semantic::ValidatedControlBundle>> {
        self.selected_control.clone()
    }

    pub(crate) fn mapped_region_source(&self) -> Option<&dyn MappedRegionSource> {
        self.mapped_region_source.as_deref()
    }

    pub(crate) fn cloned_mapped_region_source(&self) -> Option<Arc<dyn MappedRegionSource>> {
        self.mapped_region_source.clone()
    }

    /// In-place object homes to repair before any object body is read
    /// (Undo/Redo logging). Single-region stores only.
    pub(crate) fn object_home_repairs(
        &self,
        view: &BlockRegionBackendView<'_>,
    ) -> Result<Vec<undo_recovery::RecoveredObjectHomeRepair>> {
        self.undo_metadata.object_home_repairs(view)
    }

    /// Whether the log holds an uncommitted undo image (linear memory or
    /// object), whose rollback committed versions must keep suppressing.
    pub(crate) fn has_pending_undo_images(&self) -> bool {
        self.undo_metadata.has_pending()
    }

    /// Version floor for tmemory created from this recovered storage: the
    /// highest undo version left in the log.
    pub(crate) fn tmemory_version_floor(&self) -> u64 {
        u64::from(self.undo_metadata.max_logged_version())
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
    let Ok(domain) = packed_granule_domain(winner.logical_id) else {
        return Ok(RecoveredWinnerClassification::Ignored);
    };

    match domain {
        PackedGranuleDomain::TMemorySize => Ok(RecoveredWinnerClassification::TMemorySize(
            classify_tmemory_size_winner(region, data_chunk_index, winner)?,
        )),
        PackedGranuleDomain::TGlobal | PackedGranuleDomain::TTable => {
            Ok(RecoveredWinnerClassification::Roots(RecoveredRootWinner {
                logical_id: winner.logical_id,
                version: winner.version,
                roots: classify_root_object_ids(region, data_chunk_index, winner, domain)?,
            }))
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
                #[cfg(test)]
                let observation = crate::runtime::transaction::recovery_measurement::token();
                handles.push(scope.spawn(
                    move || -> Result<
                        RecoveryWorkerBatch<Vec<(usize, RecoveredWinnerClassification)>>,
                    > {
                        #[cfg(test)]
                        let _observation = observation.enter();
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
    let mut tmemory_size_winners = Vec::new();
    let mut root_object_ids = Vec::new();
    let mut root_winners = Vec::new();

    for item in classifications {
        match item {
            RecoveredWinnerClassification::TMemorySize(winner) => {
                tmemory_size_winners.push(winner);
            }
            RecoveredWinnerClassification::Roots(root) => {
                root_object_ids.extend_from_slice(&root.roots);
                root_winners.push(root);
            }
            RecoveredWinnerClassification::Ignored => {}
        }
    }

    root_object_ids.sort_unstable();
    root_object_ids.dedup();
    Ok(RecoveredClassifiedWinners {
        tmemory_size_winners,
        root_object_ids,
        root_winners,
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
                !SELECTED_IS_OFFSET
                    || object_header.flags
                        & crate::runtime::transaction::direct_address::DIRECT_OBJECT_RECORD_FLAG
                        != 0,
                "recovered object uses the old non-direct record format"
            );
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

const ROOT_OBJECT_REF_BYTES: usize = <SelectedAddressing as Addressing>::ROOT_SLOT_BYTES;

fn decode_root_object_refs(payload: &[u8]) -> Result<Vec<u64>> {
    if SELECTED_IS_OFFSET {
        ensure!(
            payload.len() % ROOT_OBJECT_REF_BYTES == 0,
            "direct root payload is not a sequence of 16-byte slots"
        );
        let mut roots = Vec::new();
        for slot in payload.chunks_exact(ROOT_OBJECT_REF_BYTES) {
            if let Some((_, id)) = SelectedAddressing::decode_root_slot(slot)? {
                roots.push(id.object_index);
            }
        }
        return Ok(roots);
    }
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

fn decode_direct_root_targets(
    payload: &[u8],
) -> Result<
    Vec<(
        crate::runtime::transaction::direct_address::PersistentDirectRef,
        crate::runtime::transaction::ObjectId,
    )>,
> {
    ensure!(
        payload.len() % ROOT_OBJECT_REF_BYTES == 0,
        "invalid direct root slots"
    );
    let mut targets = Vec::new();
    for slot in payload.chunks_exact(ROOT_OBJECT_REF_BYTES) {
        if let Some(target) = SelectedAddressing::decode_root_slot(slot)? {
            targets.push(target);
        }
    }
    Ok(targets)
}

#[cfg(all(test, feature = "transaction-address-offset"))]
fn validate_direct_root_addresses(
    region: &BlockRegionBackendView<'_>,
    index: &DataChunkIndex,
    payload: &[u8],
) -> Result<()> {
    validate_direct_root_targets(region, index, &decode_direct_root_targets(payload)?)
}

fn validate_direct_root_targets(
    region: &BlockRegionBackendView<'_>,
    index: &DataChunkIndex,
    targets: &[(
        crate::runtime::transaction::direct_address::PersistentDirectRef,
        crate::runtime::transaction::ObjectId,
    )],
) -> Result<()> {
    for &(reference, identity) in targets {
        let block = u32::try_from(reference.file_offset() / BLOCK_SIZE as u64)?;
        let offset = u32::try_from(reference.file_offset() % BLOCK_SIZE as u64)?;
        let meta = region.block_meta(block)?;
        validate_direct_root_allocation(reference, meta)?;
        with_publication_payload(region, index, block, offset, &mut |outer, _, bytes| {
            // Preserve the old error order before reading the inner prefix.
            unpack_object_granule_id(outer.logical_id)?;
            let inner = TxObjectHeader::read_from_prefix(bytes)?;
            validate_direct_root_object(identity, outer, inner, bytes.len())?;
            Ok(())
        })?;
    }
    Ok(())
}

/// Fixed allocation check shared with ranged selected-root validation.
fn validate_direct_root_allocation(
    reference: crate::runtime::transaction::direct_address::PersistentDirectRef,
    meta: super::durable_log::BlockMeta,
) -> Result<()> {
    ensure!(
        meta.is_active_or_sealed()?
            && meta.kind()? == BlockKind::ObjectData
            && meta.generation == reference.generation(),
        "direct root physical generation or allocation mismatch"
    );
    Ok(())
}

/// Validate only the actual outer header, object prefix and framed length.
/// There is no root/object body checksum to infer from these fixed checks.
fn validate_direct_root_object(
    identity: crate::runtime::transaction::ObjectId,
    outer: TxDataRecordHeader,
    inner: TxObjectHeader,
    payload_len: usize,
) -> Result<()> {
    use crate::runtime::transaction::direct_address::DIRECT_OBJECT_RECORD_FLAG;
    let (domain, object) = unpack_object_granule_id(outer.logical_id)?;
    ensure!(
        outer.role()? == TxDataRecordRole::TObjectPub
            && outer.kind == domain as u16
            && object == identity.object_index
            && inner.object_id == identity.object_index
            && inner.version == outer.version
            && inner.type_layout_id == outer.type_info
            && inner.record_len == payload_len as u64
            && inner.flags & DIRECT_OBJECT_RECORD_FLAG != 0
            && object_domain_matches_object_kind(domain, inner.kind),
        "direct root physical address does not match cached identity or object header"
    );
    TypeLayoutId::new(inner.type_layout_id).context("direct root layout is zero")?;
    Ok(())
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
    let mut targets = Vec::new();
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
            if expected_domain == PackedGranuleDomain::TGlobal {
                ensure!(
                    payload.len() == ROOT_OBJECT_REF_BYTES,
                    "global root payload must contain exactly one nullable reference"
                );
            }
            if SELECTED_IS_OFFSET {
                targets = decode_direct_root_targets(payload)?;
            }
            decoded_roots = Some(decode_root_object_refs(payload)?);
            Ok(())
        },
    )?;
    // Target validation may read the same backing. Finish the root byte
    // callback first so nested resolution never reacquires its exclusive gate.
    if SELECTED_IS_OFFSET {
        validate_direct_root_targets(region, data_chunk_index, &targets)?;
    }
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
    entry: Option<TxLogEntry>,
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
    // Metadata validation may itself read this backing through a mapped
    // backend. Complete it before exposing any payload slice.
    if let Some(entry) = entry {
        validate_gc_record_blocks(region, entry, payload_len)?;
    }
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
    with_publication_payload_impl(region, data_chunk_index, data_block, data_offset, None, f)
}

/// Resolve metadata before borrowing payload bytes, including for backends whose
/// block metadata is itself mapped. Callbacks perform owned decoding only.
fn with_validated_publication_payload(
    region: &BlockRegionBackendView<'_>,
    data_chunk_index: &DataChunkIndex,
    entry: TxLogEntry,
    f: &mut dyn FnMut(TxDataRecordHeader, usize, &[u8]) -> Result<()>,
) -> Result<()> {
    with_publication_payload_impl(
        region,
        data_chunk_index,
        entry.data_block,
        entry.data_offset,
        Some(entry),
        f,
    )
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
    if SELECTED_IS_OFFSET {
        let _ = (source, winner, expected_domain);
        bail!("direct root recovery requires a native region metadata view");
    }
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
            if expected_domain == PackedGranuleDomain::TGlobal {
                ensure!(
                    payload.len() == ROOT_OBJECT_REF_BYTES,
                    "global root payload must contain exactly one nullable reference"
                );
            }
            decoded_roots = Some(decode_root_object_refs(payload)?);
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
    fn new(_num_blocks: usize) -> Self {
        Self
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
        chunk_tail_offset(region, header)?;
        ensure!(
            chunk_end <= region.num_blocks() && start_block_index == cursor,
            "transactional chunk index extent mismatch"
        );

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

        // The persistent block table already supplies this address mapping.
        // Read one chunk header instead of rebuilding a block-sized RAM index.
        let meta = region.block_meta(data_block)?;
        ensure!(
            meta.is_active_or_sealed()?
                && matches!(
                    meta.kind()?,
                    BlockKind::ObjectData | BlockKind::LinearUndo | BlockKind::RedoLog
                ),
            "publication data record is not inside a data chunk"
        );
        let start = region.block_meta(meta.chunk_start)?;
        ensure!(
            start.is_active_or_sealed()?
                && start.kind == meta.kind
                && start.chunk_start == meta.chunk_start
                && start.chunk_blocks == meta.chunk_blocks
                && start.generation == meta.generation,
            "publication data chunk identity mismatch"
        );
        let header = region.data_chunk_header(meta.chunk_start)?;
        ensure!(
            header.magic == DATA_CHUNK_MAGIC && header.chunk_blocks == meta.chunk_blocks,
            "publication data chunk header mismatch"
        );
        let chunk_start_block = meta.chunk_start as usize;
        let chunk_end_block_exclusive = chunk_start_block
            .checked_add(meta.chunk_blocks as usize)
            .context("publication chunk end overflow")?;
        ensure!(
            block >= chunk_start_block
                && block < chunk_end_block_exclusive
                && chunk_end_block_exclusive <= region.num_blocks(),
            "publication data record is not inside a data chunk"
        );

        let in_chunk = block
            .checked_sub(chunk_start_block)
            .and_then(|delta| delta.checked_mul(region.block_size()))
            .and_then(|offset| offset.checked_add(in_block))
            .context("publication data record offset overflow")?;
        ensure!(
            in_chunk >= size_of::<DataChunkHeader>(),
            "publication data record points into data chunk header"
        );
        let record_end = in_chunk
            .checked_add(size_of::<TxDataRecordHeader>())
            .context("publication data record offset overflow")?;
        ensure!(
            record_end <= chunk_tail_offset(region, header)?,
            "publication data record is not fully inside a data chunk"
        );

        let chunk_start_byte_offset = chunk_start_block
            .checked_mul(region.block_size())
            .context("publication chunk offset overflow")?;
        let record_offset = chunk_start_byte_offset
            .checked_add(in_chunk)
            .context("publication data record offset overflow")?;
        let chunk_tail_offset = chunk_start_byte_offset
            .checked_add(chunk_tail_offset(region, header)?)
            .context("publication data record offset overflow")?;
        Ok((record_offset, chunk_tail_offset))
    }
}

fn discover_region(region: &BlockRegionBackendView<'_>) -> Result<DiscoveredRegion> {
    let mut data_chunk_index = DataChunkIndex::new(region.num_blocks());
    let streams = discover_streams_impl(region, Some(&mut data_chunk_index))?;
    Ok(DiscoveredRegion {
        streams,
        data_chunk_index,
    })
}

/// Discover streams using allocation metadata and log/data-chunk headers only.
/// The caller holds the region stable throughout discovery and subsequent scan.
/// No object record, publication address or data-tail index is inspected here;
/// this is not commit evidence or validation of a stream's payloads. Callers
/// selecting application logs should use `closed_cuts::is_application_log_stream`.
pub(crate) fn discover_streams(
    region: &BlockRegionBackendView<'_>,
) -> Result<Vec<RecoveredStream>> {
    discover_streams_impl(region, None)
}

fn discover_streams_impl(
    region: &BlockRegionBackendView<'_>,
    mut data_chunk_index: Option<&mut DataChunkIndex>,
) -> Result<Vec<RecoveredStream>> {
    let mut streams = BTreeMap::<u32, DiscoveredStreamParts>::new();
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
                let blocks = &mut streams.entry(header.stream_id).or_default().log_blocks;
                if matches!(
                    header.stream_id,
                    crate::runtime::transaction::PAGED_GC_STREAM
                        | closed_cuts::REMOVED_DIRECTORY_STREAM
                        | control::GC_CONTROL_STREAM
                        | control::GC_CARRIER_STREAM
                ) || (header.stream_id == crate::runtime::transaction::GC_RELOCATION_STREAM
                    && data_chunk_index.is_some())
                {
                    // PGC discovery scans physical headers independently and
                    // needs no vector of historical log blocks for replay.
                    // The full recovery path still uses its existing relocation
                    // reader; metadata-only certificate scanning needs ALL
                    // relocation log blocks for committed transaction grouping.
                    retain_latest_gc_part(blocks, header.block_seq, start_block)?;
                } else {
                    blocks.push((header.block_seq, start_block));
                }
                block += 1;
            }
            DATA_CHUNK_MAGIC => {
                if !matches!(
                    meta.kind()?,
                    BlockKind::ObjectData | BlockKind::LinearUndo | BlockKind::RedoLog
                ) {
                    block += 1;
                    continue;
                }
                let header = region.data_chunk_header(start_block)?;
                let chunk_blocks = validated_chunk_blocks(region, block, start_block, header)?;
                let chunks = &mut streams.entry(header.stream_id).or_default().data_chunks;
                if matches!(
                    header.stream_id & 0x3fff_ffff,
                    crate::runtime::transaction::PAGED_GC_STREAM
                        | crate::runtime::transaction::GC_RELOCATION_STREAM
                        | crate::runtime::transaction::GC_COPY_STREAM
                        | closed_cuts::REMOVED_DIRECTORY_STREAM
                        | control::GC_CONTROL_STREAM
                        | control::GC_CARRIER_STREAM
                ) {
                    retain_latest_gc_part(chunks, header.chunk_seq, start_block)?;
                    // Addressed GC pages use their own validated reader. They
                    // are never application publications or DGC1 replay data.
                } else {
                    chunks.push((header.chunk_seq, start_block));
                    if let Some(index) = data_chunk_index.as_deref_mut() {
                        index.push_chunk(region, block, start_block, chunk_blocks, header)?;
                    }
                }
                block += chunk_blocks;
            }
            _ => {
                block += 1;
            }
        }
    }

    Ok(streams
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
        .collect())
}

fn retain_latest_gc_part(parts: &mut Vec<(u32, u32)>, sequence: u32, block: u32) -> Result<()> {
    if let Some(&(old_sequence, old_block)) = parts.first() {
        ensure!(
            sequence != old_sequence || block == old_block,
            "duplicate paged GC stream block sequence"
        );
        if sequence <= old_sequence {
            return Ok(());
        }
        parts.clear();
    }
    parts.push((sequence, block));
    Ok(())
}

fn expected_data_kind(role: TxLogEntryRole) -> BlockKind {
    match role {
        TxLogEntryRole::TObjectPub | TxLogEntryRole::Gc => BlockKind::ObjectData,
        TxLogEntryRole::TMemoryUndo => BlockKind::LinearUndo,
        TxLogEntryRole::RedoImage => BlockKind::RedoLog,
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
    relocations: &relocations::RelocationIndex,
    winner_sink: Option<&std::sync::Mutex<resident_winners::ResidentWinnerBuilder>>,
) -> Result<StreamReplay> {
    let mut replay = StreamReplay::default();
    // PGC owns an exclusive stream of independent full-snapshot publications.
    // Its latest committed manifest is validated by the bounded manifest scan
    // before application replay. Never decode its superseded payloads
    // into DGC1 history, winners, or application commit counts.
    if matches!(
        stream.stream_id,
        crate::runtime::transaction::PAGED_GC_STREAM
            | crate::runtime::transaction::GC_RELOCATION_STREAM
            | closed_cuts::REMOVED_DIRECTORY_STREAM
            | control::GC_CONTROL_STREAM
            | control::GC_CARRIER_STREAM
    ) {
        return Ok(replay);
    }
    #[cfg(test)]
    crate::runtime::transaction::recovery_measurement::native(|n, valid| {
        crate::runtime::transaction::recovery_measurement::increment(
            &mut n.ordinary_stream_visits,
            valid,
        )
    });
    let mut pending: Option<PendingTransaction> = None;

    for &log_block in &stream.log_blocks {
        let entries = region.log_block_entries(log_block)?;
        for entry in entries {
            #[cfg(test)]
            crate::runtime::transaction::recovery_measurement::native(|n, valid| {
                crate::runtime::transaction::recovery_measurement::increment(
                    &mut n.ordinary_examined_entry_visits,
                    valid,
                )
            });
            ensure!(
                entry.validate_crc32(),
                "transactional recovery found corrupt log entry in stream {} block {}",
                stream.stream_id,
                log_block
            );
            let txid = txid(entry);

            if pending.as_ref().is_some_and(|txn| txn.txid != txid) {
                if let Some(txn) = pending.take() {
                    for entry in txn.entries {
                        match entry.role()? {
                            TxLogEntryRole::TMemoryUndo => replay.loose_undo_entries.push(entry),
                            TxLogEntryRole::RedoImage => replay.loose_redo_entries.push(entry),
                            _ => {}
                        }
                    }
                }
            }
            let txn = pending.get_or_insert_with(|| PendingTransaction {
                txid,
                entries: Vec::new(),
            });

            if is_final_lp(entry) {
                if entry.role()? != TxLogEntryRole::Gc {
                    #[cfg(test)]
                    crate::runtime::transaction::recovery_measurement::native(|n, valid| {
                        crate::runtime::transaction::recovery_measurement::increment(
                            &mut n.ordinary_application_commit_visits,
                            valid,
                        )
                    });
                    replay.application_commits = replay
                        .application_commits
                        .checked_add(1)
                        .context("application frontier count overflow")?;
                }
                txn.entries.push(entry);
                for committed in &txn.entries {
                    if committed.role()? == TxLogEntryRole::TMemoryUndo {
                        replay.committed_undo_entries.push(*committed);
                        continue;
                    }
                    if committed.role()? == TxLogEntryRole::RedoImage {
                        replay.committed_redo_entries.push(*committed);
                        continue;
                    }
                    // Object publications enter reduction as metadata only.
                    // Roots, memory and control records keep their own existing
                    // validation paths; object bodies are checked after version
                    // selection, using the original generation and provenance.
                    let original = *committed;
                    let committed = relocations.redirect_metadata(original)?;
                    let object_publication = committed.role()? == TxLogEntryRole::TObjectPub
                        && unpack_object_granule_id(committed.logical_id).is_ok();
                    let root_or_size = committed.role()? == TxLogEntryRole::TObjectPub
                        && matches!(
                            packed_granule_domain(committed.logical_id),
                            Ok(PackedGranuleDomain::TGlobal
                                | PackedGranuleDomain::TTable
                                | PackedGranuleDomain::TMemorySize)
                        );
                    if !object_publication && !root_or_size {
                        if !validate_entry_data_block(region, committed)? {
                            ensure!(
                                committed.role()? != TxLogEntryRole::Gc,
                                "committed GC data generation or block kind mismatch"
                            );
                            if committed.role()? == TxLogEntryRole::TObjectPub {
                                // Superseded root/size records may already be
                                // reclaimed. Keep their metadata in reduction:
                                // a missing newest record must never expose an
                                // older root or restore an obsolete memory size.
                                replay.missing_publications.push(RecoveryWinner {
                                    logical_id: committed.logical_id,
                                    version: committed.version,
                                    data_block: committed.data_block,
                                    data_offset: committed.data_offset,
                                });
                            } else {
                                continue;
                            }
                        } else {
                            validate_committed_entry(region, data_chunk_index, committed)?;
                        }
                    }
                    if committed.role()? == TxLogEntryRole::TObjectPub {
                        #[cfg(test)]
                        crate::runtime::transaction::recovery_measurement::native(|n, valid| {
                            crate::runtime::transaction::recovery_measurement::increment(
                                &mut n.publication_reduction_visits,
                                valid,
                            )
                        });
                        let winner = RecoveryWinner {
                            logical_id: committed.logical_id,
                            version: committed.version,
                            data_block: committed.data_block,
                            data_offset: committed.data_offset,
                        };
                        if let Some(sink) = winner_sink {
                            sink.lock()
                                .map_err(|_| format_err!("recovery winner builder mutex poisoned"))?
                                .push_with_origin(
                                    winner,
                                    original.data_block,
                                    original.data_offset,
                                )?;
                        } else {
                            replay.winners.push(winner);
                        }
                    } else if committed.role()? == TxLogEntryRole::Gc {
                        with_validated_publication_payload(
                            region,
                            data_chunk_index,
                            committed,
                            &mut |header, _, payload| {
                                replay.gc_records.push(RecoveredGcRecord::decode(
                                    header,
                                    payload,
                                    stream.stream_id,
                                    committed,
                                )?);
                                Ok(())
                            },
                        )?;
                    }
                }
                pending = None;
            } else {
                txn.entries.push(entry);
            }
        }
    }

    if let Some(txn) = pending.take() {
        for entry in txn.entries {
            match entry.role()? {
                TxLogEntryRole::TMemoryUndo => replay.loose_undo_entries.push(entry),
                TxLogEntryRole::RedoImage => replay.loose_redo_entries.push(entry),
                _ => {}
            }
        }
    }

    Ok(replay)
}

fn validate_gc_record_blocks(
    region: &BlockRegionBackendView<'_>,
    entry: TxLogEntry,
    payload_len: usize,
) -> Result<()> {
    let first = region.block_meta(entry.data_block)?;
    let record_end = (entry.data_offset as usize)
        .checked_add(size_of::<TxDataRecordHeader>())
        .and_then(|offset| offset.checked_add(payload_len))
        .context("GC record block range overflow")?;
    let last = entry
        .data_block
        .checked_add(u32::try_from((record_end - 1) / region.block_size())?)
        .context("GC record block range overflow")?;
    ensure!(
        first.chunk_start <= entry.data_block
            && last
                < first
                    .chunk_start
                    .checked_add(first.chunk_blocks)
                    .context("GC chunk block range overflow")?,
        "GC record extends outside chunk identity"
    );
    for block in first.chunk_start..=last {
        let meta = region.block_meta(block)?;
        ensure!(
            meta.is_active_or_sealed()?
                && meta.kind()? == BlockKind::ObjectData
                && meta.generation == entry.data_block_generation()
                && meta.chunk_start == first.chunk_start
                && meta.chunk_blocks == first.chunk_blocks
                && meta.owner_thread == first.owner_thread,
            "GC record chunk identity or generation mismatch"
        );
    }
    Ok(())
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
        TxLogEntryRole::Gc => ensure!(
            data_header.role()? == TxDataRecordRole::Gc,
            "GC data record has non-GC role"
        ),
        TxLogEntryRole::RedoImage => ensure!(
            data_header.role()? == TxDataRecordRole::RedoImage,
            "redo data record has non-redo role"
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

/// Redo replay for granules whose newest committed after-image body is still
/// present. A retired newest body was already installed (retirement follows
/// the home flush), so the granule needs nothing, and an older retained image
/// must never be replayed over it.
fn tmemory_redo_replays(
    region: &BlockRegionBackendView<'_>,
    data_chunk_index: &DataChunkIndex,
    committed: &[TxLogEntry],
) -> Result<Vec<RecoveredTMemoryUndoRollback>> {
    let mut newest = BTreeMap::<u64, TxLogEntry>::new();
    for &entry in committed {
        ensure!(
            entry.role()? == TxLogEntryRole::RedoImage,
            "redo replay received a non-redo entry"
        );
        match newest.get(&entry.logical_id) {
            Some(current) if current.version == entry.version => {
                bail!("two committed redo images share one tmemory granule version")
            }
            Some(current) if current.version > entry.version => {}
            _ => {
                newest.insert(entry.logical_id, entry);
            }
        }
    }
    let mut replays = Vec::new();
    for entry in newest.into_values() {
        if !validate_entry_data_block(region, entry)? {
            continue;
        }
        let mut replay = None;
        with_publication_payload(
            region,
            data_chunk_index,
            entry.data_block,
            entry.data_offset,
            &mut |data_header, _, new_granule_bytes| {
                ensure!(
                    data_header.role()? == TxDataRecordRole::RedoImage,
                    "tmemory redo data record has non-redo role"
                );
                ensure!(
                    data_header.logical_id == entry.logical_id
                        && data_header.version == entry.version,
                    "tmemory redo record does not match its log entry"
                );
                ensure!(
                    data_header.kind == PackedGranuleDomain::TMemory as u16,
                    "tmemory redo data record kind is not TMemory"
                );
                replay = Some(RecoveredTMemoryUndoRollback {
                    logical_id: entry.logical_id,
                    version: entry.version,
                    data_block: entry.data_block,
                    data_offset: entry.data_offset,
                    old_granule_bytes: new_granule_bytes.to_vec(),
                });
                Ok(())
            },
        )?;
        replays.push(replay.context("tmemory redo replay did not observe payload")?);
    }
    Ok(replays)
}

/// Both undo rollbacks and redo replays are "write these bytes to this
/// granule's home", so recovery reports them in one list. A store holds the
/// images of one scheme only, so a granule never has both.
fn merge_redo_replays(
    repairs: &mut Vec<RecoveredTMemoryUndoRollback>,
    replays: Vec<RecoveredTMemoryUndoRollback>,
) -> Result<()> {
    if replays.is_empty() {
        return Ok(());
    }
    let undone = repairs.iter().map(|r| r.logical_id).collect::<BTreeSet<_>>();
    ensure!(
        replays.iter().all(|r| !undone.contains(&r.logical_id)),
        "a tmemory granule has both undo and redo images"
    );
    repairs.extend(replays);
    Ok(())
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
mod test_support;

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

    struct ParserViewSource<'a, 'b>(&'a BlockRegionBackendView<'b>);
    impl core::fmt::Debug for ParserViewSource<'_, '_> {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.debug_struct("ParserViewSource").finish_non_exhaustive()
        }
    }
    impl MappedRegionSource for ParserViewSource<'_, '_> {
        fn with_mapped_slice(
            &self,
            offset: usize,
            len: usize,
            visit: &mut dyn FnMut(&[u8]) -> Result<()>,
        ) -> Result<()> {
            self.0.with_mapped_slice(offset, len, visit)
        }
    }

    fn trace_parser_objects(
        region: &VMemoryBlockRegion,
        recovered: &RecoveredRegion,
        objects: &[RecoveredObjectWinner],
        roots: &[u64],
    ) -> Result<crate::runtime::transaction::PersistentRecoveryGcReport> {
        crate::runtime::transaction::ObjectTable::persistent_recovery_gc_report(
            &recovered.type_layouts,
            objects,
            roots,
            &ParserViewSource(&region.view()),
        )
    }

    fn append_gc_for_test(
        region: &mut VMemoryBlockRegion,
        record: &RecoveredGcRecord,
        committed: bool,
    ) -> DataRecordLocation {
        let stream = region.stream_cursor(record.stream_id);
        let location = region
            .append_data_record(stream, &record.encode().unwrap())
            .unwrap();
        let mut entry = TxLogEntry::new(
            record.epoch,
            record.txid,
            (record.txid << 1) | u32::from(committed),
            location.data_block,
            location.data_offset,
        );
        entry.set_role(TxLogEntryRole::Gc);
        entry
            .set_data_block_generation(region.block_meta(location.data_block).unwrap().generation)
            .unwrap();
        entry.seal_crc32();
        region.append_log_entry(stream, entry).unwrap();
        location
    }

    fn gc_record_for_test(
        stream_id: u32,
        txid: u32,
        epoch: u64,
        sequence: u64,
    ) -> RecoveredGcRecord {
        RecoveredGcRecord {
            stream_id,
            txid,
            epoch,
            sequence,
            payload: vec![11, 22, 33],
        }
    }

    #[test]
    fn gc_recovery_replays_committed_batch_in_append_order() {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let first = gc_record_for_test(7, 1, 9, 4);
        let second = gc_record_for_test(7, 1, 3, 8);
        append_gc_for_test(&mut region, &first, false);
        append_gc_for_test(&mut region, &second, true);
        let recovered = recover_region_for_test(&region).unwrap();
        assert_eq!(recovered.gc_records, vec![first, second]);
        assert!(recovered.winners.is_empty());
        assert!(
            recovered
                .materialize_reachable_objects()
                .unwrap()
                .is_empty()
        );
        assert!(recovered.application_frontier.is_empty());
    }

    #[test]
    fn gc_application_frontier_counts_retired_application_commit() {
        let region = sample_region_with_stale_generation_committed_entry();
        let recovered = recover_region_for_test(&region).unwrap();
        assert_eq!(recovered.winners.len(), 1); // Committed metadata survives missing backing.
        assert!(
            recovered
                .materialize_reachable_objects()
                .unwrap()
                .is_empty()
        );
        assert_eq!(recovered.committed_object_floors().unwrap().1[&41], 9);
        assert_eq!(recovered.application_frontier, BTreeMap::from([(1, 1)]));
    }

    #[test]
    fn gc_application_frontier_excludes_uncommitted_application_tail() {
        let region = sample_region_with_trailing_uncommitted_tx();
        let recovered = recover_region_for_test(&region).unwrap();
        assert_eq!(recovered.application_frontier, BTreeMap::from([(1, 1)]));
    }

    #[test]
    fn gc_application_frontier_merges_same_stream_across_regions() {
        let mut first = synthetic_type_layout_region_input(struct_layout(22));
        first.recovered.application_frontier = BTreeMap::from([(7, 2), (8, 3)]);
        let mut second = synthetic_type_layout_region_input(struct_layout(22));
        second.recovered.application_frontier = BTreeMap::from([(7, 4), (9, 5)]);
        let recovered = RecoveredRegion::merge_region_set(vec![first, second]).unwrap();
        assert_eq!(
            recovered.application_frontier,
            BTreeMap::from([(7, 6), (8, 3), (9, 5)])
        );
    }

    #[test]
    fn gc_recovery_ignores_torn_uncommitted_batch() {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let first = gc_record_for_test(7, 1, 1, 0);
        append_gc_for_test(&mut region, &first, true);
        let location = append_gc_for_test(&mut region, &gc_record_for_test(7, 2, 1, 1), false);
        append_gc_for_test(&mut region, &gc_record_for_test(7, 2, 1, 2), false);
        rewrite_data_record_header(&mut region, location, |header| {
            header.payload_len = u32::MAX
        });
        assert_eq!(
            recover_region_for_test(&region).unwrap().gc_records,
            vec![first.clone()]
        );
        let last = gc_record_for_test(7, 3, 2, 0);
        append_gc_for_test(&mut region, &last, true);
        assert_eq!(
            recover_region_for_test(&region).unwrap().gc_records,
            vec![first, last]
        );
    }

    #[test]
    fn gc_recovery_rejects_duplicate_identity_across_streams() {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        append_gc_for_test(&mut region, &gc_record_for_test(7, 1, 1, 0), true);
        append_gc_for_test(&mut region, &gc_record_for_test(8, 2, 1, 0), true);
        assert!(
            recover_region_for_test(&region)
                .unwrap_err()
                .to_string()
                .contains("duplicate committed GC record")
        );
    }

    #[test]
    fn gc_recovery_rejects_stale_generation() {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let location = append_gc_for_test(&mut region, &gc_record_for_test(7, 1, 1, 0), true);
        region
            .bump_block_generation_for_test(location.data_block)
            .unwrap();
        assert!(
            recover_region_for_test(&region)
                .unwrap_err()
                .to_string()
                .contains("generation or block kind mismatch")
        );
    }

    #[test]
    fn gc_recovery_rejects_stale_continuation_block_generation() {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let mut record = gc_record_for_test(7, 1, 1, 0);
        record.payload = vec![0x5a; 2 * BLOCK_SIZE];
        let location = append_gc_for_test(&mut region, &record, true);
        region
            .bump_block_generation_for_test(location.data_block + 1)
            .unwrap();
        assert!(
            recover_region_for_test(&region)
                .unwrap_err()
                .to_string()
                .contains("chunk identity or generation mismatch")
        );
    }

    #[test]
    fn gc_recovery_rejects_mismatched_stream_identity() {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let record = gc_record_for_test(8, 1, 1, 0);
        let stream = region.stream_cursor(7);
        let location = region
            .append_data_record(stream, &record.encode().unwrap())
            .unwrap();
        let mut entry = TxLogEntry::new(1, 1, 3, location.data_block, location.data_offset);
        entry.set_role(TxLogEntryRole::Gc);
        entry
            .set_data_block_generation(region.block_meta(location.data_block).unwrap().generation)
            .unwrap();
        entry.seal_crc32();
        region.append_log_entry(stream, entry).unwrap();
        assert!(
            recover_region_for_test(&region)
                .unwrap_err()
                .to_string()
                .contains("GC record stream identity mismatch")
        );
    }

    #[test]
    fn gc_recovery_rejects_corrupt_committed_payload() {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let location = append_gc_for_test(&mut region, &gc_record_for_test(7, 1, 1, 0), true);
        let offset = location.data_block as usize * BLOCK_SIZE
            + location.data_offset as usize
            + size_of::<TxDataRecordHeader>()
            + 12;
        region.write(offset, &[0xff]).unwrap();
        assert!(
            recover_region_for_test(&region)
                .unwrap_err()
                .to_string()
                .contains("GC record checksum mismatch")
        );
    }

    #[test]
    fn gc_recovery_rejects_mismatched_data_identity() {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let location = append_gc_for_test(&mut region, &gc_record_for_test(7, 1, 1, 0), true);
        rewrite_data_record_header(&mut region, location, |header| header.logical_id += 1);
        assert!(
            recover_region_for_test(&region)
                .unwrap_err()
                .to_string()
                .contains("logical id does not match")
        );
    }

    #[test]
    fn recovery_stream_discovery_matches_full_discovery_without_body_validation() {
        let region = sample_region_with_two_streams();
        let metadata = discover_streams(&region.view()).unwrap();
        let full = discover_region(&region.view()).unwrap().streams;
        assert_eq!(metadata.len(), full.len());
        for (metadata, full) in metadata.iter().zip(&full) {
            assert_eq!(metadata.stream_id, full.stream_id);
            assert_eq!(metadata.log_blocks, full.log_blocks);
            assert_eq!(metadata.data_chunks, full.data_chunks);
        }
        assert_eq!(
            metadata.iter().map(|s| s.stream_id).collect::<Vec<_>>(),
            [1, 2]
        );
    }

    #[test]
    fn recovery_stream_discovery_keeps_complete_relocation_log_sequence() {
        use crate::runtime::transaction::{GC_RELOCATION_STREAM, PAGED_GC_STREAM};
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        // Allocate out of sequence order to check logical ordering too.
        let later = region.alloc_log_block(GC_RELOCATION_STREAM, 1).unwrap();
        let earlier = region.alloc_log_block(GC_RELOCATION_STREAM, 0).unwrap();
        let paged_old = region.alloc_log_block(PAGED_GC_STREAM, 0).unwrap();
        let paged_latest = region.alloc_log_block(PAGED_GC_STREAM, 1).unwrap();
        let metadata = discover_streams(&region.view()).unwrap();
        let relocation = metadata
            .iter()
            .find(|s| s.stream_id == GC_RELOCATION_STREAM)
            .unwrap();
        assert_eq!(relocation.log_blocks, [earlier, later]);
        let paged = metadata
            .iter()
            .find(|s| s.stream_id == PAGED_GC_STREAM)
            .unwrap();
        assert_eq!(paged.log_blocks, [paged_latest]);
        assert!(!paged.log_blocks.contains(&paged_old));
        // Preserve existing full recovery's separate relocation-reader policy.
        let full = discover_region(&region.view()).unwrap();
        let relocation = full
            .streams
            .iter()
            .find(|s| s.stream_id == GC_RELOCATION_STREAM)
            .unwrap();
        assert_eq!(relocation.log_blocks, [later]);
    }

    #[test]
    fn recovery_stream_discovery_does_not_build_object_data_index() {
        let mut region = sample_region_with_multiblock_publication_pointer_in_later_block();
        let streams = discover_streams(&region.view()).unwrap();
        let chunk = streams
            .iter()
            .flat_map(|s| &s.data_chunks)
            .copied()
            .next()
            .unwrap();
        let mut header = region.view().data_chunk_header(chunk).unwrap();
        // The extent is still valid, but the publication tail is unusable.
        // Origin capture must not index/validate this possibly obsolete data.
        header.tail_block_delta = header.chunk_blocks;
        header.tail_in_block = 1;
        region
            .write(chunk as usize * BLOCK_SIZE, &header.as_bytes())
            .unwrap();
        let metadata = discover_streams(&region.view()).unwrap();
        assert_eq!(metadata.len(), streams.len());
        assert_eq!(metadata[0].log_blocks, streams[0].log_blocks);
        assert_eq!(metadata[0].data_chunks, streams[0].data_chunks);
        assert!(
            discover_region(&region.view())
                .unwrap_err()
                .to_string()
                .contains("tail exceeds")
        );
        // Structural chunk extents still must be valid on both paths.
        header.chunk_blocks = 0;
        region
            .write(chunk as usize * BLOCK_SIZE, &header.as_bytes())
            .unwrap();
        assert!(
            discover_streams(&region.view())
                .unwrap_err()
                .to_string()
                .contains("zero blocks")
        );
        assert!(discover_region(&region.view()).is_err());
    }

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

        append_publication_record(&mut region, stream_a, stream_a_cursor, 0, 0x1000, 1, 11);
        append_publication_record(&mut region, stream_b, stream_b_cursor, 0, 0x1001, 1, 22);
        append_publication_record(&mut region, stream_a, stream_a_cursor, 1, 0x1000, 2, 33);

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
            default.committed_object_floors().unwrap(),
            serial.committed_object_floors().unwrap(),
            "serial recovery object metadata should match default recovery"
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
    fn entry_observation_keeps_successful_bulk_retrieval_before_read_fault() {
        use super::super::block_region::{BlockRegionBackend, RegionChunk};
        use super::super::durable_log::{BlockMeta, StorageIncarnation};
        struct ReadFault<'a> {
            region: &'a VMemoryBlockRegion,
            fail_at: usize,
        }
        impl BlockRegionBackend for ReadFault<'_> {
            fn volatile_replay_incarnation(&self) -> Option<StorageIncarnation> {
                BlockRegionBackend::volatile_replay_incarnation(self.region)
            }
            fn block_size(&self) -> usize {
                self.region.block_size()
            }
            fn num_blocks(&self) -> usize {
                self.region.num_blocks()
            }
            fn bytes_len(&self) -> usize {
                self.region.bytes_len()
            }
            fn line_mark_count(&self) -> usize {
                BlockRegionBackend::line_mark_count(self.region)
            }
            fn block_meta(&self, block: u32) -> Result<BlockMeta> {
                BlockRegionBackend::block_meta(self.region, block)
            }
            fn alloc_chunk(&mut self, _: usize) -> Result<RegionChunk> {
                unreachable!()
            }
            fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
                ensure!(offset != self.fail_at, "observer injected entry read fault");
                self.region.read(offset, len)
            }
            fn write(&mut self, _: usize, _: &[u8]) -> Result<()> {
                unreachable!()
            }
            fn flush(&self, _: usize, _: usize) -> Result<()> {
                unreachable!()
            }
            fn fence(&self) -> Result<()> {
                unreachable!()
            }
        }
        let mut region = sample_region_with_two_streams();
        let discovered = discover_region(&region.view()).unwrap();
        let block = discovered.streams[0].log_blocks[0];
        let original = region.view().log_block_entry(block, 0).unwrap();
        write_log_entries(&mut region, block, &[original, original]);
        let fault = ReadFault {
            region: &region,
            fail_at: block as usize * BLOCK_SIZE
                + size_of::<LogBlockHeader>()
                + size_of::<TxLogEntry>(),
        };
        let view = BlockRegionBackendView::new(&fault);
        let observation = crate::runtime::transaction::recovery_measurement::begin();
        assert!(
            view.log_block_entries(block)
                .unwrap_err()
                .to_string()
                .contains("injected entry read fault")
        );
        assert_eq!(view.log_block_entry(block, 0).unwrap(), original);
        let sample = observation.finish();
        assert!(sample.valid);
        assert_eq!(sample.native.ordinary_entry_visits, 1);
        assert_eq!(sample.native.ordinary_examined_entry_visits, 0);
        assert_eq!(sample.native.addressed_entry_visits, 1);
        assert_eq!(sample.native.unique_physical_entries, 1);
        assert_eq!(sample.native.repeated_physical_entry_visits, 1);
        assert_eq!(sample.native.entry_crc_validations, 2);
    }

    #[test]
    fn parallel_replay_observation_retains_failed_and_sibling_worker_work() {
        let mut region = sample_region_with_two_streams();
        let discovered = discover_region(&region.view()).unwrap();
        assert_eq!(discovered.streams.len(), 2);
        corrupt_log_entry_data_block(&mut region, discovered.streams[0].log_blocks[0], 0);
        let observation = crate::runtime::transaction::recovery_measurement::begin();
        let result = replay_streams_parallel(
            &region.view(),
            &discovered.streams,
            &discovered.data_chunk_index,
            2,
            &relocations::RelocationIndex::default(),
            None,
        );
        assert!(result.is_err());
        let sample = observation.finish();
        assert!(sample.valid);
        assert_eq!(sample.native.ordinary_stream_visits, 2);
        assert!(sample.native.ordinary_entry_visits >= 2);
        assert!(sample.native.entry_crc_validations < sample.native.ordinary_entry_visits);
        assert_eq!(sample.native.ordinary_application_commit_visits, 1);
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

        append_publication_record(&mut region, 1, stream1, 0, 0x1000, 1, 11);
        append_publication_record(&mut region, 2, stream2, 0, 0x1001, 1, 22);
        append_publication_record(&mut region, 1, stream1, 1, 0x1000, 2, 44);
        append_committed_object_update(
            &mut region,
            3,
            stream3,
            0,
            pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap(),
            1,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            ObjectPayload::Struct(vec![ObjectValue::I32(33)]),
        );
        append_committed_root_update(
            &mut region,
            4,
            stream4,
            0,
            pack_test_granule_id(PackedGranuleDomain::TGlobal, 1),
            1,
            &[Some(41)],
        );
        append_tmemory_undo_record(
            &mut region,
            5,
            stream5,
            0,
            pack_test_granule_id(PackedGranuleDomain::TMemory, 7),
            3,
            &[9, 8, 7, 6],
            false,
        );

        let serial_observation = crate::runtime::transaction::recovery_measurement::begin();
        let serial = recover_region_with_options(
            &region.view(),
            type_layouts.clone(),
            RecoveryOptions {
                parallelism: RecoveryParallelism::Serial,
            },
        )
        .unwrap();
        let serial_sample = serial_observation.finish();
        let parallel_observation = crate::runtime::transaction::recovery_measurement::begin();
        let parallel = recover_region_with_options(
            &region.view(),
            type_layouts,
            RecoveryOptions {
                parallelism: RecoveryParallelism::Workers(2),
            },
        )
        .unwrap();
        let parallel_sample = parallel_observation.finish();
        assert!(serial_sample.valid && parallel_sample.valid);
        assert!(parallel_sample.native.propagated_scope_entries > 0);
        assert!(parallel_sample.native.ordinary_entry_visits > 0);
        assert!(parallel_sample.native.ordinary_application_commit_visits > 0);
        assert_eq!(
            serial_sample.native.ordinary_entry_visits,
            parallel_sample.native.ordinary_entry_visits
        );
        assert_eq!(
            serial_sample.native.ordinary_application_commit_visits,
            parallel_sample.native.ordinary_application_commit_visits
        );
        assert_eq!(
            serial_sample.native.unique_physical_entries,
            parallel_sample.native.unique_physical_entries
        );
        assert_eq!(
            serial_sample.native.cursor_entry_visits,
            parallel_sample.native.cursor_entry_visits
        );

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
        assert_eq!(
            serial.committed_object_floors().unwrap(),
            parallel.committed_object_floors().unwrap()
        );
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
            0,
            pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap(),
            1,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            ObjectPayload::Struct(vec![ObjectValue::I32(11)]),
        );
        append_committed_object_update(
            &mut region,
            1,
            stream,
            1,
            pack_object_granule_id(PackedGranuleDomain::TStruct, 42).unwrap(),
            2,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            ObjectPayload::Struct(vec![ObjectValue::I32(22)]),
        );
        append_committed_root_update(
            &mut region,
            1,
            stream,
            2,
            pack_test_granule_id(PackedGranuleDomain::TGlobal, 1),
            3,
            &[Some(41)],
        );
        append_committed_root_update(
            &mut region,
            1,
            stream,
            3,
            pack_test_granule_id(PackedGranuleDomain::TTable, 2),
            4,
            &[Some(42), Some(41), None],
        );
        append_committed_tmemory_size_update(&mut region, 1, stream, 4, Some(7), 4, 5, 8);
        append_committed_tmemory_size_update(&mut region, 1, stream, 5, Some(8), 2, 6, 16);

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
            recovered_serial
                .materialize_objects_for_diagnostics(&region.view())
                .unwrap(),
            recovered_parallel
                .materialize_objects_for_diagnostics(&region.view())
                .unwrap()
        );
        assert_eq!(
            recovered_serial.application_frontier,
            recovered_parallel.application_frontier
        );
        assert_eq!(recovered_serial.gc_records, recovered_parallel.gc_records);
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
        let observation = crate::runtime::transaction::recovery_measurement::begin();
        let err = recover_region_for_test(&region).unwrap_err();
        let sample = observation.finish();
        assert!(sample.valid);
        assert!(sample.native.cursor_entry_visits > 0);
        assert!(
            sample.native.entry_crc_validations
                < sample.native.cursor_entry_visits
                    + sample.native.ordinary_entry_visits
                    + sample.native.addressed_entry_visits
        );
        assert!(err.to_string().contains("corrupt committed scan log entry"));
    }

    #[test]
    fn recovery_replays_latest_object_record_per_object_id() {
        let region = sample_region_with_competing_object_updates();
        let recovered = recover_region_for_test(&region).unwrap();
        let objects = recovered
            .materialize_objects_for_diagnostics(&region.view())
            .unwrap();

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
        let record = test_support::scalar_object_body(&record);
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
        let winners = recovered
            .materialize_objects_for_diagnostics(&region.view())
            .unwrap();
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
    fn decoded_root_bindings_survive_release_of_physical_root_source() {
        let region = sample_region_with_rewritten_global_root();
        let mut recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
        let logical_id = pack_test_granule_id(PackedGranuleDomain::TGlobal, 1);
        assert_eq!(
            recovered.root_winners,
            vec![RecoveredRootWinner {
                logical_id,
                version: 2,
                roots: vec![42],
            }]
        );
        // Decoded values must not require another body read at module binding.
        recovered.mapped_region_source = None;
        recovered.winners.clear();
        drop(region);
        assert_eq!(
            recovered.committed_global_root_bindings().unwrap(),
            vec![(
                logical_id,
                Some(crate::runtime::transaction::ObjectId { object_index: 42 })
            )]
        );
    }

    #[test]
    fn decoded_root_winners_preserve_null_global_and_empty_table_replacements() {
        let mut region = sample_region_with_object_rooted_by_global();
        let stream = region.alloc_stream(2).unwrap();
        let global = pack_test_granule_id(PackedGranuleDomain::TGlobal, 1);
        append_committed_root_update(&mut region, 2, stream, 0, global, 2, &[None]);
        let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
        assert!(recovered.root_object_ids.is_empty());
        assert_eq!(recovered.root_winners.len(), 1);
        assert_eq!(recovered.root_winners[0].version, 2);
        assert!(recovered.root_winners[0].roots.is_empty());
        assert_eq!(
            recovered.committed_global_root_bindings().unwrap(),
            vec![(global, None)]
        );

        let mut region = sample_region_with_object_rooted_by_table();
        let stream = region.alloc_stream(2).unwrap();
        let table = pack_test_granule_id(PackedGranuleDomain::TTable, 1);
        append_committed_root_update(&mut region, 2, stream, 0, table, 2, &[]);
        let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
        assert!(recovered.root_object_ids.is_empty());
        assert_eq!(
            recovered.root_winners,
            vec![RecoveredRootWinner {
                logical_id: table,
                version: 2,
                roots: vec![],
            }]
        );
        assert!(recovered.committed_global_root_bindings().is_err());
    }

    #[test]
    fn decoded_root_missing_committed_null_replacement_cannot_resurrect_old_root() {
        let mut region = sample_region_with_object_rooted_by_global();
        let stream = region.alloc_stream(2).unwrap();
        let global = pack_test_granule_id(PackedGranuleDomain::TGlobal, 1);
        append_committed_root_update(&mut region, 2, stream, 0, global, 2, &[None]);
        let before = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
        assert!(before.root_object_ids.is_empty());
        let latest = before
            .winners
            .iter()
            .find(|w| w.logical_id == global)
            .unwrap();
        assert_eq!(latest.version, 2);
        region
            .bump_block_generation_for_test(latest.data_block)
            .unwrap();
        let result = recover_region(&region.view(), TypeLayoutRegistry::default());
        assert!(
            result.is_err(),
            "missing committed null replacement resurrected {:?}",
            result.as_ref().map(|r| &r.root_object_ids)
        );
    }

    #[test]
    fn decoded_global_rejects_extra_references_instead_of_truncating() {
        for values in [vec![], vec![None, Some(41)], vec![Some(41), Some(42)]] {
            let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
            let stream = region.alloc_stream(1).unwrap();
            let global = pack_test_granule_id(PackedGranuleDomain::TGlobal, 1);
            append_committed_root_update(&mut region, 1, stream, 0, global, 1, &values);
            let error = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap_err();
            assert!(format!("{error:#}").contains("global root payload"));
        }
    }

    #[test]
    fn recovery_file_backed_tmemory_pages_uses_max_across_legacy_owner_keys() {
        let recovered = RecoveredRegion {
            selected_control: None,
            control_object_allocation_floor: 0,
            undo_metadata: UndoMetadata::default(),
            application_frontier: BTreeMap::new(),
            forgotten_application_commits: 0,
            gc_records: Vec::new(),
            gc_manifest: None,
            streams: Vec::new(),
            winners: Vec::new(),

            object_metadata: Default::default(),
            nonobject_metadata: Default::default(),
            nonobject_sources: Default::default(),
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
            root_winners: Vec::new(),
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
    fn recovery_rejects_duplicate_committed_object_version() {
        let region = sample_region_with_duplicate_object_version();
        let err = recover_region_for_test(&region).unwrap_err();
        assert!(
            err.to_string()
                .contains("duplicate committed object version")
        );
    }

    // Semantic merge fixtures contain real committed origins and durable roots.
    // Synthetic descriptor fixtures below test offset arithmetic only.
    fn rooted_file_object_input(
        path: &std::path::Path,
        region_index: u32,
        version: u32,
        value: i32,
    ) -> (RecoveredRegionInput, DataRecordLocation) {
        use super::super::block_region::FileBackedMemoryBlockRegion;
        let mut region = FileBackedMemoryBlockRegion::create_for_test(path, 32).unwrap();
        let stream_id = 7 + region_index;
        let stream = region.stream_cursor(stream_id);
        let record = encode_object_record_for_test(
            41,
            version,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            &ObjectPayload::Struct(vec![ObjectValue::I32(value)]),
        )
        .unwrap();
        let record = test_support::scalar_object_body(&record);
        let logical = pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap();
        let bytes = TMemory::encode_publication_data_record(
            logical,
            version,
            PackedGranuleDomain::TStruct as u16,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            &record,
        )
        .unwrap();
        let location = region.append_data_record(stream, &bytes).unwrap();
        let mut entry = TxLogEntry::new(
            logical,
            version,
            3,
            location.data_block,
            location.data_offset,
        );
        entry
            .set_data_block_generation(
                region
                    .view()
                    .block_meta(location.data_block)
                    .unwrap()
                    .generation,
            )
            .unwrap();
        entry.seal_crc32();
        region.append_log_entry(stream, entry).unwrap();
        let root_logical = (PackedGranuleDomain::TGlobal as u64) << 60;
        let root_bytes = TMemory::encode_publication_data_record(
            root_logical,
            version,
            PackedGranuleDomain::TGlobal as u16,
            0,
            &crate::runtime::transaction::persist::test_support::encode_root_slots_for_test(&[
                Some((
                    crate::runtime::transaction::ObjectId { object_index: 41 },
                    crate::runtime::transaction::persist::DurableDataRecordPointer {
                        chunk_start_block: location.chunk_start_block,
                        data_block: location.data_block,
                        data_offset: location.data_offset,
                        data_block_generation: region
                            .view()
                            .block_meta(location.data_block)
                            .unwrap()
                            .generation,
                        durable_region_index: 0,
                    },
                )),
            ])
            .unwrap(),
        )
        .unwrap();
        let root = region.append_data_record(stream, &root_bytes).unwrap();
        let mut entry =
            TxLogEntry::new(root_logical, version, 5, root.data_block, root.data_offset);
        entry
            .set_data_block_generation(
                region
                    .view()
                    .block_meta(root.data_block)
                    .unwrap()
                    .generation,
            )
            .unwrap();
        entry.seal_crc32();
        region.append_log_entry(stream, entry).unwrap();
        let recovered = recover_region_with_region_index(
            &region.view(),
            region.load_type_layout_metadata().unwrap(),
            RecoveryOptions::default(),
            region_index,
        )
        .unwrap();
        let input = RecoveredRegionInput {
            recovered,
            mapped_source: region.view().mapped_region_source().unwrap(),
            mapped_len: region.view().bytes_len(),
        };
        (input, location)
    }

    #[test]
    fn merged_recovered_regions_latest_object_version_across_two_inputs_wins() {
        let dir = tempfile::tempdir().unwrap();
        let (input1, _) = rooted_file_object_input(&dir.path().join("first"), 0, 1, 11);
        let (input2, selected) = rooted_file_object_input(&dir.path().join("second"), 1, 3, 33);
        let block_base = u32::try_from(input1.mapped_len / BLOCK_SIZE).unwrap();
        let merged = RecoveredRegion::merge_region_set(vec![input1, input2]).unwrap();
        assert_eq!(merged.root_object_ids, [41]);
        let winners = merged.materialize_reachable_objects().unwrap();
        assert_eq!(winners.len(), 1);
        assert_eq!(winners[0].object_id, 41);
        assert_eq!(winners[0].version, 3);
        assert_eq!(winners[0].data_block, block_base + selected.data_block);
        assert_eq!(
            winners[0].data_record_offset,
            (block_base + selected.data_block) as usize * BLOCK_SIZE
                + selected.data_offset as usize
        );
    }

    #[test]
    fn merged_recovered_regions_equal_version_conflicting_origins_reject() {
        let dir = tempfile::tempdir().unwrap();
        let (first, _) = rooted_file_object_input(&dir.path().join("first"), 0, 7, 11);
        let (second, _) = rooted_file_object_input(&dir.path().join("second"), 1, 7, 22);
        let error = RecoveredRegion::merge_region_set(vec![first, second]).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("distinct committed ordinary origins for object 41 version 7")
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
        let expected_record = test_support::scalar_object_body(&expected_record);
        let dir = tempfile::tempdir().unwrap();
        let (input1, _) = rooted_file_object_input(&dir.path().join("first"), 0, 1, 11);
        let (input2, _) = rooted_file_object_input(&dir.path().join("second"), 1, 3, 33);
        let merged = RecoveredRegion::merge_region_set(vec![input1, input2]).unwrap();
        let source = merged.cloned_mapped_region_source().unwrap();
        let winner = merged.materialize_reachable_objects().unwrap().remove(0);
        let mut observed = Vec::new();
        winner
            .with_source_record_bytes(source.as_ref(), &mut |bytes| {
                observed.extend_from_slice(bytes);
                Ok(())
            })
            .unwrap();
        assert_eq!(observed, expected_record);
    }

    #[test]
    fn merged_recovered_regions_composite_mapped_source_rejects_slice_spanning_multiple_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let (first, _) = rooted_file_object_input(&dir.path().join("first"), 0, 1, 11);
        let (second, _) = rooted_file_object_input(&dir.path().join("second"), 1, 3, 33);
        let boundary = first.mapped_len;
        let merged = RecoveredRegion::merge_region_set(vec![first, second]).unwrap();
        let source = merged.cloned_mapped_region_source().unwrap();
        let error = source
            .with_mapped_slice(boundary - 1, 2, &mut |_| Ok(()))
            .unwrap_err();
        assert!(error.to_string().contains("spans multiple source regions"));
    }

    #[test]
    fn composite_immutable_pin_preserves_physical_backing_and_local_coordinates() -> Result<()> {
        use super::super::block_region::FileBackedMapping;
        let mut first = FileBackedMapping::new_temp(64)?;
        let mut second = FileBackedMapping::new_temp(64)?;
        first.write(3, &11u32.to_le_bytes())?;
        second.write(3, &22u32.to_le_bytes())?;
        let source = CompositeMappedRegionSource::new(
            vec![
                CompositeMappedRegionSegment {
                    byte_base: 0,
                    byte_len: 64,
                    source: Arc::new(first.clone()),
                },
                CompositeMappedRegionSegment {
                    byte_base: 64,
                    byte_len: 64,
                    source: Arc::new(second.clone()),
                },
            ],
            128,
        );
        let left = source.pin_immutable_range(3, 4)?.unwrap();
        let right = source.pin_immutable_range(67, 4)?.unwrap();
        assert_eq!(left.backing_key(), &first.storage_coordination_key()?);
        assert_eq!(right.backing_key(), &second.storage_coordination_key()?);
        assert_ne!(left.backing_key(), right.backing_key());
        assert_eq!((left.source_offset(), right.source_offset()), (3, 3));
        for (offset, pin) in [(3, &left), (67, &right)] {
            let (key, local) = source
                .storage_coordination_key_for_range(offset, 4)?
                .unwrap();
            assert_eq!(pin.backing_key(), &key);
            assert_eq!(pin.source_offset(), local);
            assert_eq!(pin.len(), 4);
        }
        let boundary = source.pin_immutable_range(64, 0)?.unwrap();
        assert_eq!(boundary.backing_key(), right.backing_key());
        assert_eq!(boundary.source_offset(), 0);
        for (offset, len) in [(63, 2), (128, 0), (128, 1), (usize::MAX, 2)] {
            assert!(source.pin_immutable_range(offset, len).is_err());
        }
        // Independent mapping generations remain valid after ordinary writer
        // growth and after dropping the composite and original writer aliases.
        second.remap_len(128)?;
        drop(source);
        drop(first);
        drop(second);
        for (pin, expected) in [(&left, 11u32), (&right, 22u32)] {
            // SAFETY: these test-owned application bytes are initialized and
            // immutable, and no actor can retire, reuse or truncate the backing.
            let actual = unsafe {
                pin.with_range(0, 4, |bytes| {
                    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
                })
            }?;
            assert_eq!(actual, expected);
        }
        Ok(())
    }

    #[test]
    fn composite_immutable_pin_preserves_unsupported_source_fallback() -> Result<()> {
        #[derive(Debug)]
        struct Unsupported;
        impl MappedRegionSource for Unsupported {
            fn with_mapped_slice(
                &self,
                offset: usize,
                len: usize,
                visit: &mut dyn FnMut(&[u8]) -> Result<()>,
            ) -> Result<()> {
                ensure!(offset == 3 && len == 4, "unexpected fallback range");
                visit(&17u32.to_le_bytes())
            }
        }
        let source = CompositeMappedRegionSource::new(
            vec![CompositeMappedRegionSegment {
                byte_base: 0,
                byte_len: 64,
                source: Arc::new(Unsupported),
            }],
            64,
        );
        assert!(source.pin_immutable_range(3, 4)?.is_none());
        let mut value = None;
        source.with_mapped_slice(3, 4, &mut |bytes| {
            value = Some(u32::from_le_bytes(bytes.try_into().unwrap()));
            Ok(())
        })?;
        assert_eq!(value, Some(17));
        Ok(())
    }

    #[test]
    fn composite_mapped_source_authenticates_actual_two_region_backing_ranges() {
        let dir = tempfile::tempdir().unwrap();
        let (first, _) = rooted_file_object_input(&dir.path().join("first"), 0, 1, 11);
        let (second, _) = rooted_file_object_input(&dir.path().join("second"), 1, 3, 33);
        let boundary = first.mapped_len;
        let first_identity = first.mapped_source.storage_coordination_key().unwrap();
        let second_identity = second.mapped_source.storage_coordination_key().unwrap();
        assert_ne!(first_identity, second_identity);
        let merged = RecoveredRegion::merge_region_set(vec![first, second]).unwrap();
        let source = merged.cloned_mapped_region_source().unwrap();
        assert_eq!(
            source.storage_coordination_key_for_range(17, 23).unwrap(),
            Some((first_identity, 17))
        );
        assert_eq!(
            source
                .storage_coordination_key_for_range(boundary + 31, 47)
                .unwrap(),
            Some((second_identity.clone(), 31))
        );
        assert_eq!(
            source
                .storage_coordination_key_for_range(boundary, 0)
                .unwrap(),
            Some((second_identity, 0))
        );
        // A composite has no single backing identity, even with authenticated ranges.
        assert!(source.storage_coordination_key().is_err());
    }

    #[test]
    fn composite_mapped_source_rejects_cross_region_and_invalid_backing_ranges() {
        let dir = tempfile::tempdir().unwrap();
        let (first, _) = rooted_file_object_input(&dir.path().join("first"), 0, 1, 11);
        let (second, _) = rooted_file_object_input(&dir.path().join("second"), 1, 3, 33);
        let boundary = first.mapped_len;
        let total = boundary + second.mapped_len;
        let merged = RecoveredRegion::merge_region_set(vec![first, second]).unwrap();
        let source = merged.cloned_mapped_region_source().unwrap();
        let error = source
            .storage_coordination_key_for_range(boundary - 1, 2)
            .unwrap_err();
        assert!(error.to_string().contains("spans multiple source regions"));
        assert!(source.storage_coordination_key_for_range(total, 1).is_err());
        assert!(source.storage_coordination_key_for_range(total, 0).is_err());
        assert!(
            source
                .storage_coordination_key_for_range(usize::MAX, 1)
                .is_err()
        );
    }

    #[test]
    fn merged_recovered_regions_defer_table_bodies_or_reject_corrupt_offset_root_prefix() {
        use super::super::block_region::FileBackedMemoryBlockRegion;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("corrupt-selected-body");
        let (input, location) = rooted_file_object_input(&path, 0, 7, 11);
        let mut writer = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        writer
            .write(
                location.data_block as usize * BLOCK_SIZE + location.data_offset as usize,
                &[255; 24],
            )
            .unwrap();
        #[cfg(feature = "transaction-address-offset")]
        {
            // Direct durable roots authenticate the physical header before a
            // merged result can escape; this corrupt prefix fails at that gate.
            let before = writer.view().read(0, writer.view().bytes_len()).unwrap();
            let error = RecoveredRegion::merge_region_set(vec![input]).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("publication data record extends beyond data chunk tail")
            );
            assert_eq!(
                writer.view().read(0, writer.view().bytes_len()).unwrap(),
                before
            );
            return;
        }
        // Ordinary origins and root bytes are retained; merging their metadata
        // must not dereference this corrupt selected object body.
        let merged = RecoveredRegion::merge_region_set(vec![input]).unwrap();
        assert_eq!(merged.root_object_ids, [41]);
        assert_eq!(merged.committed_object_floors().unwrap().1[&41], 7);
        assert!(merged.materialize_reachable_objects().is_err());
    }

    #[test]
    fn merged_root_and_size_selection_skips_missing_older_region_but_rejects_missing_latest() {
        for missing_latest in [false, true] {
            let first = file_root_and_tmemory_region_input(
                0,
                !missing_latest,
                1,
                Some(41),
                1,
                2,
                vec![],
                vec![],
            );
            let second = file_root_and_tmemory_region_input(
                1,
                missing_latest,
                2,
                None,
                2,
                7,
                vec![],
                vec![],
            );
            let merged = RecoveredRegion::merge_region_set(vec![first, second]);
            if missing_latest {
                assert!(
                    merged
                        .unwrap_err()
                        .to_string()
                        .contains("selected nonobject body missing or reused")
                );
            } else {
                let merged = merged.unwrap();
                assert!(merged.root_object_ids.is_empty());
                assert_eq!(
                    merged.committed_global_root_bindings().unwrap(),
                    vec![(pack_test_granule_id(PackedGranuleDomain::TGlobal, 1), None)]
                );
                assert_eq!(merged.tmemory_size_winners[0].new_pages, 7);
            }
        }
    }

    #[test]
    fn merged_recovered_regions_root_and_tmemory_size_merge_respects_latest_version() {
        let input1 = file_root_and_tmemory_region_input(
            0,
            false,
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
        let input2 = file_root_and_tmemory_region_input(
            1,
            false,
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
        assert!(
            recovered
                .materialize_reachable_objects()
                .unwrap()
                .is_empty()
        );
        let objects = recovered
            .materialize_objects_for_diagnostics(&region.view())
            .unwrap();
        assert!(trace_parser_objects(&region, &recovered, &objects, &[41]).is_err());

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
        assert!(
            recovered
                .materialize_reachable_objects()
                .unwrap()
                .is_empty()
        );
        let objects = recovered
            .materialize_objects_for_diagnostics(&region.view())
            .unwrap();
        assert!(trace_parser_objects(&region, &recovered, &objects, &[41]).is_err());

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
        let objects = recovered
            .materialize_objects_for_diagnostics(&region.view())
            .unwrap();

        assert_eq!(objects.len(), 1);
        let mark = trace_parser_objects(&region, &recovered, &objects, &[41]).unwrap();
        assert_eq!(mark.mark.reachable.len(), 1);
        assert!(mark.mark.invalid_roots.is_empty());
        assert!(mark.mark.dangling_refs.is_empty());
        assert_eq!(objects[0].object_id, 41);
        assert_eq!(objects[0].type_layout_id, layout.id().get());
        assert!(recovered.type_layouts.contains(layout.id()));
    }

    #[test]
    fn recovery_accepts_array_object_with_matching_array_layout() {
        let layout = array_layout(102);
        let region = sample_region_with_matching_array_layout(layout.clone());
        let recovered = recover_region_for_test(&region).unwrap();
        let objects = recovered
            .materialize_objects_for_diagnostics(&region.view())
            .unwrap();

        assert_eq!(objects.len(), 1);
        let mark = trace_parser_objects(&region, &recovered, &objects, &[42]).unwrap();
        assert_eq!(mark.mark.reachable.len(), 1);
        assert!(mark.mark.invalid_roots.is_empty());
        assert!(mark.mark.dangling_refs.is_empty());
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
    fn recovery_retains_stale_generation_metadata_without_reading_dead_body() {
        let region = sample_region_with_stale_generation_committed_entry();
        let recovered = recover_region_for_test(&region).unwrap();

        assert_eq!(recovered.winners.len(), 1);
        assert!(
            recovered
                .materialize_reachable_objects()
                .unwrap()
                .is_empty()
        );
        assert!(
            recovered
                .materialize_objects_for_diagnostics(&region.view())
                .is_err()
        );
        assert!(
            recovered
                .materialize_reachable_objects()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn recovery_rejects_required_stale_generation_loose_end_tmemory_undo() {
        let region = sample_region_with_stale_generation_loose_end_tmemory_undo();
        let error = recover_region_for_test(&region).unwrap_err();
        assert!(
            format!("{error:#}")
                .contains("required uncovered tmemory undo body is missing or reused")
        );
    }

    #[test]
    fn recovery_ignores_tmemory_undo_for_committed_transaction() {
        let region = sample_region_with_committed_tmemory_undo();
        let recovered = recover_region_for_test(&region).unwrap();

        assert_eq!(recovered.winners.len(), 0);
        assert_eq!(recovered.tmemory_undo_rollbacks.len(), 0);
    }

    #[test]
    fn model_recovery_rejects_distinct_publications_at_duplicate_pointer() {
        let region = sample_region_with_duplicate_lp_pointer();
        // Equal physical pointers do not make two different final LP positions
        // the same canonical publication. Exact certificate replay is tested
        // separately and remains idempotent.
        let error = recover_region_for_test(&region).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("distinct committed ordinary origins")
        );
    }

    #[test]
    fn model_recovery_rejects_corrupt_log_entry_crc() {
        let region = sample_region_with_corrupt_non_final_log_entry();
        let err = recover_region_for_test(&region).unwrap_err();

        assert!(err.to_string().contains("corrupt committed scan log entry"));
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
        let recovered = recover_region_for_test(&region).unwrap();
        // Explicit parser validation; metadata scanning never reads this body.
        let err = recovered
            .materialize_objects_for_diagnostics(&region.view())
            .unwrap_err();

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
        let recovered = recover_region_for_test(&region).unwrap();
        // Explicit parser validation; metadata scanning never reads this body.
        let err = recovered
            .materialize_objects_for_diagnostics(&region.view())
            .unwrap_err();

        assert!(
            err.to_string()
                .contains("outer type layout id does not match object record")
        );
    }

    #[test]
    fn model_recovery_rejects_object_publication_outer_domain_kind_mismatch() {
        let region = sample_region_with_object_publication_outer_domain_kind_mismatch();
        let recovered = recover_region_for_test(&region).unwrap();
        // Explicit parser validation; metadata scanning never reads this body.
        let err = recovered
            .materialize_objects_for_diagnostics(&region.view())
            .unwrap_err();

        assert!(
            err.to_string()
                .contains("outer kind does not match object record kind")
        );
    }

    #[test]
    fn model_recovery_rejects_publication_pointer_outside_data_chunk() {
        let region = sample_region_with_publication_pointer_outside_data_chunk();
        let recovered = recover_region_for_test(&region).unwrap();
        // Explicit parser validation; metadata scanning never reads this body.
        let err = recovered
            .materialize_objects_for_diagnostics(&region.view())
            .unwrap_err();

        let chain = format!("{err:#}");
        assert!(
            chain.contains("publication data chunk header mismatch"),
            "{chain}"
        );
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
        // Decoded-root/prefix fixture only: explicit data-only target frames,
        // no object LPs and no graph-liveness claim.
        let payload = test_support::framing_only_root_slots(region, object_ids).unwrap();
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
        // Decoded-root/prefix fixture only: explicit data-only target frames,
        // no object LPs and no graph-liveness claim.
        let payload = test_support::framing_only_root_slots(region, object_ids).unwrap();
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
        let object_record = test_support::scalar_object_body(&object_record);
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

    fn synthetic_type_layout_region_input(layout: PersistentTypeLayout) -> RecoveredRegionInput {
        let source =
            crate::runtime::vm::block_region::new_synthetic_recovered_winner_source_for_test();
        let mut type_layouts = TypeLayoutRegistry::default();
        type_layouts.insert(layout).unwrap();
        RecoveredRegionInput {
            recovered: RecoveredRegion {
                selected_control: None,
                control_object_allocation_floor: 0,
                undo_metadata: UndoMetadata::default(),
                application_frontier: BTreeMap::new(),
                forgotten_application_commits: 0,
                gc_records: Vec::new(),
                gc_manifest: None,
                streams: Vec::new(),
                winners: Vec::new(),

                object_metadata: Default::default(),
                nonobject_metadata: Default::default(),
                nonobject_sources: Default::default(),
                tmemory_size_winners: Vec::new(),
                type_layouts,
                root_object_ids: Vec::new(),
                root_winners: Vec::new(),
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

    fn file_root_and_tmemory_region_input(
        region_index: u32,
        invalidate_bodies: bool,
        root_version: u32,
        root: Option<u64>,
        tmemory_size_version: u32,
        tmemory_pages: u64,
        stale_root_object_ids: Vec<u64>,
        stale_tmemory_size_winners: Vec<RecoveredTMemorySizeWinner>,
    ) -> RecoveredRegionInput {
        use super::super::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};
        let directory = tempfile::tempdir().unwrap();
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("roots"), 32)
                .unwrap();
        let root_logical_id = pack_test_granule_id(PackedGranuleDomain::TGlobal, 1);
        let tmemory_logical_id = pack_tmemory_size_logical_id(Some(7), 4).unwrap();
        let stream = region.stream_cursor(7);
        let data = region.stream_cursor(0x4000_0007);
        let mut data_blocks = BTreeSet::new();
        for (txid, logical_id, version, payload) in [
            (
                1,
                root_logical_id,
                root_version,
                test_support::framing_only_root_slots(&mut region, &[root]).unwrap(),
            ),
            (
                2,
                tmemory_logical_id,
                tmemory_size_version,
                tmemory_pages.to_le_bytes().to_vec(),
            ),
        ] {
            let bytes = TMemory::encode_publication_data_record(
                logical_id,
                version,
                packed_granule_domain(logical_id).unwrap() as u16,
                0,
                &payload,
            )
            .unwrap();
            let location = region.append_data_record(data, &bytes).unwrap();
            let mut entry = TxLogEntry::new(
                logical_id,
                version,
                (txid << 1) | 1,
                location.data_block,
                location.data_offset,
            );
            entry
                .set_data_block_generation(
                    region
                        .view()
                        .block_meta(location.data_block)
                        .unwrap()
                        .generation,
                )
                .unwrap();
            entry.seal_crc32();
            region.flush_data_chunk(location.chunk_start_block).unwrap();
            region.fence().unwrap();
            let log_block = region.append_log_entry(stream, entry).unwrap();
            region.flush_log_block(log_block).unwrap();
            region.fence().unwrap();
            data_blocks.insert(location.data_block);
        }
        if invalidate_bodies {
            for block in data_blocks {
                let mut meta = region.view().block_meta(block).unwrap();
                meta.generation += 1;
                PersistentGcRegion::gc_write_block_meta(&mut region, block as usize, meta).unwrap();
            }
        }
        let mut recovered = recover_region_part(
            &region.view(),
            TypeLayoutRegistry::default(),
            RecoveryOptions::default(),
            region_index,
        )
        .unwrap();
        // Merge must derive facts from committed metadata, not stale local summaries.
        recovered.root_object_ids = stale_root_object_ids;
        recovered.tmemory_size_winners = stale_tmemory_size_winners;
        RecoveredRegionInput {
            recovered,
            mapped_source: region.view().mapped_region_source().unwrap(),
            mapped_len: region.view().bytes_len(),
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
}
