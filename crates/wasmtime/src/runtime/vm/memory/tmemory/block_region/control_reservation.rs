//! Exact physical planning and cohort reservation for control publication.
//! Preflight is read-only; a successful reservation owns the real capture
//! barrier and immutable encoded plan. Initialization and append consume only
//! planned extents. Ordinary allocator fallback is never a reserved write path.
//!
//! Carrier/control streams deliberately start in fresh data and log tails to
//! isolate old authority. A nonempty small batch therefore needs four new blocks
//! even when old tails have spare bytes; subsequent records pack those NEW tails.
//! Planning copies allocator metadata and stream state and retains one placement
//! per record. RAM/work grow with the input; there is no cap or spill mechanism.
use super::*;
use crate::runtime::transaction::persist::gc_control::ControlScope;
use crate::runtime::transaction::persist::gc_control_writer::ControlPublicationPlan;
use std::fmt;
mod pending_registration;
mod pending_transport;
pub(super) use pending_registration::{PendingControlRegistration, PendingCursorHint};
pub(crate) use pending_transport::PendingNativeRegion;
mod retry;
pub(crate) use retry::ControlRetryOutcome;
use retry::ReservedWriteMode;

#[derive(Debug)]
pub(crate) struct ControlSpaceDeficit {
    pub(crate) scope: ControlScope,
    pub(crate) required_contiguous_blocks: usize,
}
impl fmt::Display for ControlSpaceDeficit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "control publication backpressure: region {} needs {} contiguous reusable blocks",
            self.scope.region, self.required_contiguous_blocks
        )
    }
}
impl std::error::Error for ControlSpaceDeficit {}

/// Additional allocation intent, not an initialized/committed successor. Its
/// sequence must equal the corresponding observed-and-policy-restored frontier.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ControlSuccessorRequest {
    pub(crate) kind: BlockKind,
    pub(crate) stream: u32,
    pub(crate) sequence: u32,
    pub(crate) data_bytes: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ControlExtentClaim {
    start: u32,
    blocks: u32,
    generation: u32,
    kind: BlockKind,
    stream: u32,
    sequence: u32,
}
impl ControlExtentClaim {
    pub(crate) fn start(&self) -> u32 {
        self.start
    }
    pub(crate) fn blocks(&self) -> u32 {
        self.blocks
    }
    pub(crate) fn generation(&self) -> u32 {
        self.generation
    }
    pub(crate) fn stream(&self) -> u32 {
        self.stream
    }
    pub(crate) fn sequence(&self) -> u32 {
        self.sequence
    }
}

/// A future data/LP address, NOT an append receipt or committed copy proof.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ControlRecordPlacement {
    data_claim: usize,
    data_offset: usize,
    log_claim: usize,
    log_entry: u32,
}

/// No public constructor and no Clone. A coordinator-owned reservation will
/// retain this preimage until every planned allocation has been consumed.
#[derive(Debug)]
pub(crate) struct ControlRegionPlan {
    pub(super) scope: ControlScope,
    original_metas: Vec<BlockMeta>,
    original_used: Vec<u32>,
    original_streams: BTreeMap<u32, StreamState>,
    original_headers: BTreeMap<u32, ControlHeaderSnapshot>,
    pub(super) claims: Vec<ControlExtentClaim>,
    pub(super) successors: Vec<usize>,
    records: Vec<ControlRecordPlacement>,
    final_streams: BTreeMap<u32, StreamState>,
}

#[derive(Debug, Eq, PartialEq)]
enum ControlHeaderSnapshot {
    Log(LogBlockHeader),
    Data(DataChunkHeader),
}

/// Read-only inputs assembled from every actual mapped participant. These are
/// allocator facts, not a capture barrier or permission to write.
pub(super) struct ControlPlanningRegion<'a> {
    pub(super) view: BlockRegionBackendView<'a>,
    pub(super) region: u32,
    pub(super) streams: &'a BTreeMap<u32, StreamState>,
    pub(super) entries: &'a [BlockEntry],
    pub(super) successors: &'a [ControlSuccessorRequest],
}

/// Complete physical preflight. A shared coordinator must subsequently claim
/// every region atomically before this can become a write reservation.
#[derive(Debug)]
pub(crate) struct ControlCohortPlan {
    pub(super) publication: ControlPublicationPlan,
    pub(super) regions: BTreeMap<u32, ControlRegionPlan>,
}
impl ControlCohortPlan {
    pub(super) fn prepare(
        publication: ControlPublicationPlan,
        inputs: &[ControlPlanningRegion<'_>],
    ) -> Result<Self> {
        let mut regions = BTreeMap::new();
        let publisher = publication.id().scope.region;
        for input in inputs {
            ensure!(
                !regions.contains_key(&input.region),
                "duplicate control reservation region"
            );
            let geometry = if input.region == publisher {
                ControlRegionPlan::prepare(
                    &input.view,
                    input.region,
                    input.streams,
                    input.entries,
                    &publication,
                    input.successors,
                )?
            } else {
                ControlRegionPlan::prepare_successors(
                    &input.view,
                    input.region,
                    input.streams,
                    input.entries,
                    input.successors,
                )?
            };
            regions.insert(input.region, geometry);
        }
        ensure!(
            regions.contains_key(&publisher),
            "control reservation lacks its publisher region"
        );
        // No native allocation, claim installation, counter change or durable
        // preparation occurred while any later participant could still fail.
        Ok(Self {
            publication,
            regions,
        })
    }
    pub(crate) fn publication(&self) -> &ControlPublicationPlan {
        &self.publication
    }
    pub(crate) fn regions(&self) -> impl Iterator<Item = &ControlRegionPlan> {
        self.regions.values()
    }
}
impl ControlRegionPlan {
    pub(crate) fn scope(&self) -> ControlScope {
        self.scope
    }
    pub(crate) fn claims(&self) -> &[ControlExtentClaim] {
        &self.claims
    }
    pub(crate) fn record_count(&self) -> usize {
        self.records.len()
    }
    pub(crate) fn claimed_blocks(&self) -> u64 {
        self.claims.iter().map(|c| u64::from(c.blocks)).sum()
    }
    /// Revalidate under the already-live capture barrier, before any cohort
    /// claim becomes usable. Span metadata alone does not detect appends within
    /// an existing data chunk or log block.
    pub(super) fn validate_snapshot(
        &self,
        view: &BlockRegionBackendView<'_>,
        streams: &BTreeMap<u32, StreamState>,
        entries: &[BlockEntry],
    ) -> Result<()> {
        if view.mapped_region_source().is_some() {
            let mapped = MappedGcReadBackend::from_view(view)?;
            return self.validate_snapshot_actual(
                &BlockRegionBackendView::new(&mapped),
                streams,
                entries,
            );
        }
        self.validate_snapshot_actual(view, streams, entries)
    }
    fn validate_snapshot_actual(
        &self,
        view: &BlockRegionBackendView<'_>,
        streams: &BTreeMap<u32, StreamState>,
        entries: &[BlockEntry],
    ) -> Result<()> {
        let inc = view.storage_incarnation()?;
        ensure!(
            inc.high == self.scope.incarnation_high
                && inc.low == self.scope.incarnation_low
                && view.num_blocks() == self.original_metas.len()
                && streams == &self.original_streams
                && entries
                    .iter()
                    .map(|e| u32::from(e.used))
                    .eq(self.original_used.iter().copied()),
            "control reservation allocation snapshot changed"
        );
        for (block, expected) in self.original_metas.iter().enumerate() {
            ensure!(
                view.block_meta(u32::try_from(block)?)? == *expected,
                "control reservation span metadata changed"
            );
        }
        for (&block, expected) in &self.original_headers {
            let actual = match expected {
                ControlHeaderSnapshot::Log(_) => {
                    ControlHeaderSnapshot::Log(view.log_block_header(block)?)
                }
                ControlHeaderSnapshot::Data(_) => {
                    ControlHeaderSnapshot::Data(view.data_chunk_header(block)?)
                }
            };
            ensure!(
                &actual == expected,
                "control reservation log/data tail changed"
            );
        }
        Ok(())
    }

    /// Reservation admission runs this under the already-live capture barrier.
    /// Inputs are allocation facts only; this does not mint a reservation.
    pub(super) fn prepare(
        view: &BlockRegionBackendView<'_>,
        region: u32,
        streams: &BTreeMap<u32, StreamState>,
        entries: &[BlockEntry],
        publication: &ControlPublicationPlan,
        successors: &[ControlSuccessorRequest],
    ) -> Result<Self> {
        if view.mapped_region_source().is_some() {
            let actual = MappedGcReadBackend::from_view(view)?;
            return Self::prepare_actual(
                &BlockRegionBackendView::new(&actual),
                region,
                streams,
                entries,
                Some(publication),
                successors,
            );
        }
        Self::prepare_actual(
            view,
            region,
            streams,
            entries,
            Some(publication),
            successors,
        )
    }
    /// Nonpublisher partition: reserve genuine successor intents without
    /// fabricating a control envelope, batch ID, or carrier list for this scope.
    pub(super) fn prepare_successors(
        view: &BlockRegionBackendView<'_>,
        region: u32,
        streams: &BTreeMap<u32, StreamState>,
        entries: &[BlockEntry],
        successors: &[ControlSuccessorRequest],
    ) -> Result<Self> {
        if view.mapped_region_source().is_some() {
            let actual = MappedGcReadBackend::from_view(view)?;
            return Self::prepare_actual(
                &BlockRegionBackendView::new(&actual),
                region,
                streams,
                entries,
                None,
                successors,
            );
        }
        Self::prepare_actual(view, region, streams, entries, None, successors)
    }
    fn prepare_actual(
        view: &BlockRegionBackendView<'_>,
        region: u32,
        streams: &BTreeMap<u32, StreamState>,
        entries: &[BlockEntry],
        publication: Option<&ControlPublicationPlan>,
        successors: &[ControlSuccessorRequest],
    ) -> Result<Self> {
        let incarnation = view.storage_incarnation()?;
        let scope = ControlScope {
            incarnation_high: incarnation.high,
            incarnation_low: incarnation.low,
            region,
        };
        if let Some(publication) = publication {
            ensure!(
                scope == publication.id().scope,
                "control reservation publisher scope mismatch"
            );
        }
        let metas = (0..view.num_blocks())
            .map(|block| view.block_meta(u32::try_from(block)?))
            .collect::<Result<Vec<_>>>()?;
        let reserved = reserved_metadata_blocks(metas.len())?;
        ensure!(
            entries.len() == metas.len(),
            "control reservation allocator image size mismatch"
        );
        ensure!(
            metas[..reserved]
                .iter()
                .enumerate()
                .all(|(block, meta)| *meta
                    == BlockMeta::active(BlockKind::Metadata, 0, 0, block as u32, 1)),
            "control reservation reserved metadata is not allocated"
        );
        // Interrupted retirement must be repaired before admission, not as a
        // side effect of a failed reservation or a partial allocator refresh.
        for retired in retirement_repair::plan(&metas, reserved)? {
            let start = retired.chunk_start as usize;
            let end = start + retired.chunk_blocks as usize;
            ensure!(
                metas[start..end].iter().all(|meta| *meta == retired),
                "control reservation requires completed retirement repair"
            );
        }
        let physical = super::super::recovery::control::PhysicalInventory::scan(view, region)?;
        let mut headers = BTreeMap::new();
        for observed in physical.streams.values() {
            for log in &observed.logs {
                headers.insert(
                    log.block,
                    ControlHeaderSnapshot::Log(view.log_block_header(log.block)?),
                );
            }
            for &(block, _) in observed
                .object_chunks
                .values()
                .chain(observed.undo_chunks.values())
            {
                headers.insert(
                    block,
                    ControlHeaderSnapshot::Data(view.data_chunk_header(block)?),
                );
            }
        }
        let mut next = streams.clone();
        for (&stream, observed) in &physical.streams {
            let log = next.get(&stream).copied().unwrap_or_default();
            ensure!(
                log.next_log_block_seq >= observed.next_log_sequence,
                "control reservation log frontier is stale"
            );
            for (tag, floor) in [
                (0x4000_0000, observed.next_object_sequence),
                (0x8000_0000, observed.next_undo_sequence),
            ] {
                ensure!(
                    next.get(&(tag | stream))
                        .copied()
                        .unwrap_or_default()
                        .next_data_chunk_seq
                        >= floor,
                    "control reservation data frontier is stale"
                );
            }
        }
        let mut allocator = Simulation {
            scope,
            metas: metas.clone(),
            available: entries.iter().map(|e| e.used == 0).collect(),
            reserved,
            claims: Vec::new(),
        };
        let mut extra = Vec::new();
        for request in successors {
            ensure!(
                request.stream & 0x3fff_ffff != super::super::recovery::control::GC_CONTROL_STREAM
                    && request.stream & 0x3fff_ffff
                        != super::super::recovery::control::GC_CARRIER_STREAM,
                "successor intent aliases the control publication streams"
            );
            let state = next.entry(request.stream).or_default();
            let blocks = match request.kind {
                BlockKind::Log => {
                    ensure!(
                        request.stream <= 0x3fff_ffff
                            && request.data_bytes == 0
                            && request.sequence == state.next_log_block_seq,
                        "invalid log successor frontier"
                    );
                    state.next_log_block_seq = state
                        .next_log_block_seq
                        .checked_add(1)
                        .context("successor log sequence exhausted")?;
                    1
                }
                BlockKind::ObjectData | BlockKind::LinearUndo => {
                    let tag = if request.kind == BlockKind::ObjectData {
                        0x4000_0000
                    } else {
                        0x8000_0000
                    };
                    ensure!(
                        request.stream & 0xc000_0000 == tag
                            && request.sequence == state.next_data_chunk_seq,
                        "invalid data successor frontier"
                    );
                    state.next_data_chunk_seq = state
                        .next_data_chunk_seq
                        .checked_add(1)
                        .context("successor data sequence exhausted")?;
                    data_blocks(request.data_bytes)?
                }
                _ => bail!("unsupported control successor allocation kind"),
            };
            let claim =
                allocator.allocate(request.kind, request.stream, request.sequence, blocks)?;
            if request.kind == BlockKind::Log {
                state.current_log_block_start = Some(allocator.claims[claim].start);
            } else {
                state.current_data_chunk_start = Some(allocator.claims[claim].start);
            }
            extra.push(claim);
        }
        let mut data_tails: BTreeMap<u32, (usize, usize)> = BTreeMap::new();
        let mut log_tails: BTreeMap<u32, (usize, u32)> = BTreeMap::new();
        let mut records = Vec::new();
        let log_capacity = (BLOCK_SIZE - size_of::<LogBlockHeader>()) / size_of::<TxLogEntry>();
        ensure!(log_capacity > 0, "control log block has no entry capacity");
        for record in publication.into_iter().flat_map(|plan| plan.records()) {
            ensure!(record.scope() == scope, "control record scope mismatch");
            let length = record.encoded_data().len();
            let data_stream = record.data_stream();
            let reuse = data_tails
                .get(&data_stream)
                .copied()
                .filter(|(claim, used)| {
                    *used <= allocator.claims[*claim].blocks as usize * BLOCK_SIZE
                        && length <= allocator.claims[*claim].blocks as usize * BLOCK_SIZE - *used
                });
            let (data_claim, data_offset) = match reuse {
                Some(tail) => tail,
                None => {
                    let state = next.entry(data_stream).or_default();
                    let sequence = state.next_data_chunk_seq;
                    state.next_data_chunk_seq = sequence
                        .checked_add(1)
                        .context("control data sequence exhausted")?;
                    let claim = allocator.allocate(
                        BlockKind::ObjectData,
                        data_stream,
                        sequence,
                        data_blocks(length)?,
                    )?;
                    state.current_data_chunk_start = Some(allocator.claims[claim].start);
                    (claim, size_of::<DataChunkHeader>())
                }
            };
            let end = data_offset
                .checked_add(length)
                .context("control record offset overflow")?;
            data_tails.insert(data_stream, (data_claim, end));
            let reuse = log_tails
                .get(&record.stream())
                .copied()
                .filter(|(_, count)| (*count as usize) < log_capacity);
            let (log_claim, log_entry) = match reuse {
                Some(tail) => tail,
                None => {
                    let state = next.entry(record.stream()).or_default();
                    let sequence = state.next_log_block_seq;
                    state.next_log_block_seq = sequence
                        .checked_add(1)
                        .context("control log sequence exhausted")?;
                    let claim = allocator.allocate(BlockKind::Log, record.stream(), sequence, 1)?;
                    state.current_log_block_start = Some(allocator.claims[claim].start);
                    (claim, 0)
                }
            };
            log_tails.insert(
                record.stream(),
                (
                    log_claim,
                    log_entry
                        .checked_add(1)
                        .context("control LP ordinal exhausted")?,
                ),
            );
            records.push(ControlRecordPlacement {
                data_claim,
                data_offset,
                log_claim,
                log_entry,
            });
        }
        Ok(Self {
            scope,
            original_metas: metas,
            original_used: entries.iter().map(|e| u32::from(e.used)).collect(),
            original_streams: streams.clone(),
            original_headers: headers,
            claims: allocator.claims,
            successors: extra,
            records,
            final_streams: next,
        })
    }
}
fn data_blocks(length: usize) -> Result<usize> {
    size_of::<DataChunkHeader>()
        .checked_add(length)
        .context("control data extent size overflow")
        .map(|bytes| bytes.div_ceil(BLOCK_SIZE).max(1))
}
struct Simulation {
    scope: ControlScope,
    metas: Vec<BlockMeta>,
    available: Vec<bool>,
    reserved: usize,
    claims: Vec<ControlExtentClaim>,
}
impl Simulation {
    fn allocate(
        &mut self,
        kind: BlockKind,
        stream: u32,
        sequence: u32,
        blocks: usize,
    ) -> Result<usize> {
        ensure!(blocks > 0, "zero control allocation extent");
        if blocks <= self.metas.len() {
            for start in self.reserved..=self.metas.len() - blocks {
                if !self.available[start..start + blocks].iter().all(|v| *v) {
                    continue;
                }
                if let Some(generation) = reusable_chunk_generation(&self.metas, start, blocks)? {
                    let claim = ControlExtentClaim {
                        start: u32::try_from(start)?,
                        blocks: u32::try_from(blocks)?,
                        generation,
                        kind,
                        stream,
                        sequence,
                    };
                    let meta =
                        BlockMeta::active(kind, generation, stream, claim.start, claim.blocks);
                    self.metas[start..start + blocks].fill(meta);
                    self.available[start..start + blocks].fill(false);
                    let index = self.claims.len();
                    self.claims.push(claim);
                    return Ok(index);
                }
            }
        }
        Err(ControlSpaceDeficit {
            scope: self.scope,
            required_contiguous_blocks: blocks,
        }
        .into())
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod crash_matrix;

/// Actual native participant, never a caller-supplied availability bitmap.
/// Preparation borrows every participant together so a later region cannot fail
/// capacity after an earlier region has begun persistent preparation.
pub(crate) enum ControlReservationRegion<'a> {
    File {
        region: u32,
        native: &'a FileBackedMemoryBlockRegion,
        successors: &'a [ControlSuccessorRequest],
    },
    Dax {
        region: u32,
        native: &'a DaxPmemBlockRegion,
        successors: &'a [ControlSuccessorRequest],
    },
}
impl ControlReservationRegion<'_> {
    fn input(&self) -> ControlPlanningRegion<'_> {
        match self {
            Self::File {
                region,
                native,
                successors,
            } => ControlPlanningRegion {
                region: *region,
                view: native.view(),
                streams: &native.streams,
                entries: &native.block_entries,
                successors,
            },
            Self::Dax {
                region,
                native,
                successors,
            } => ControlPlanningRegion {
                region: *region,
                view: native.view(),
                streams: &native.streams,
                entries: &native.block_entries,
                successors,
            },
        }
    }
    fn policy(&self) -> Result<Option<Arc<append_policy::RegionAppendPolicy>>> {
        match self {
            Self::File { native, .. } => native.raw_append_policy_slot()?.policy(),
            Self::Dax { native, .. } => native.raw_append_policy_slot()?.policy(),
        }
    }
    fn revision(&self) -> AppendPolicyRevision {
        match self {
            Self::File { native, .. } => native.append_policy_revision,
            Self::Dax { native, .. } => native.append_policy_revision,
        }
    }
}

pub(crate) enum ControlRegionWriter<'a> {
    File(&'a mut FileBackedMemoryBlockRegion),
    Dax(&'a mut DaxPmemBlockRegion),
}

/// An exclusive, all-cohort physical claim. The real barrier excludes every
/// allocator alias for the entire token lifetime, including between I/O slices.
/// It owns the precise encoded plan; no second plan may be substituted later.
///
/// This proves allocation and write ordering, NOT snapshot completeness, copy
/// eligibility, dependency semantics or retirement authority. Required copy and
/// progress bodies must already be durable when encoded in the input plan.
/// Successor claims here initialize empty tails, not invented copy proofs.
/// Any preparation/error/drop after the first write leaves the barrier pending.
#[must_use]
pub(crate) struct ControlReservation<'gc> {
    pub(super) barrier: append_policy::CaptureBarrier<'gc>,
    pub(super) reader: crate::runtime::transaction::persist::GcPageReader,
    pub(super) cohort: Arc<ControlCohortPlan>,
    pub(super) extent_order: Vec<(u32, usize)>,
    pub(super) next_extent: usize,
    pub(super) next_record: usize,
    pub(super) failed: bool,
    pub(super) last_receipt: Option<NativeLogAppendReceipt>,
    pub(super) seal_stabilized: bool,
}
impl<'gc> ControlReservation<'gc> {
    pub(crate) fn reserve(
        barrier_slot: &mut Option<append_policy::CaptureBarrier<'gc>>,
        reader: crate::runtime::transaction::persist::GcPageReader,
        publication: ControlPublicationPlan,
        participants: &[ControlReservationRegion<'_>],
    ) -> Result<Self> {
        let barrier = barrier_slot
            .as_ref()
            .context("control reservation capture already consumed")?;
        barrier.validate_reader(&reader)?;
        let inputs: Vec<_> = participants
            .iter()
            .map(ControlReservationRegion::input)
            .collect();
        let mut ids: Vec<_> = inputs.iter().map(|input| input.region).collect();
        ids.sort_unstable();
        ensure!(
            ids == (0..reader.region_count()?).collect::<Vec<_>>(),
            "reservation must contain every actual cohort region exactly once"
        );
        // Acquisition already installed every exclusion under the canonical
        // operation-lock handshake. The owned barrier now protects all reads,
        // snapshot validation and claims; no mutex spans mapped slices or I/O.
        for (participant, input) in participants.iter().zip(&inputs) {
            ensure!(
                participant.revision() == barrier.revision(input.region)?,
                "control reservation requires a policy-restored native allocator"
            );
            reader.with_region_view(input.region, |actual| {
                ensure!(
                    actual
                        .mapped_region_source()
                        .context("capture reader lacks mapping")?
                        .storage_coordination_key()?
                        == input
                            .view
                            .mapped_region_source()
                            .context("reservation requires native mapping")?
                            .storage_coordination_key()?,
                    "reservation native participant has a different actual backing"
                );
                Ok(())
            })?;
        }
        // The encoded plan's caller-supplied frontier is not itself authority.
        // Recompute actual retained-attempt maxima plus selected scalar floors
        // while the complete cohort is excluded, before any preparation.
        let publisher = publication.id().scope.region;
        let participant = participants
            .iter()
            .find(|p| p.input().region == publisher)
            .context("reservation lacks publisher")?;
        let policy = participant.policy()?;
        let frontier = reader.with_region_view(publisher, |view| {
            let physical =
                super::super::recovery::control::PhysicalInventory::scan(view, publisher)?;
            let mut cursor =
                super::super::recovery::control::attempts::ControlAttemptCursor::default();
            while !cursor.step(view, &physical, 1024)? {}
            let attempts = cursor.finish()?;
            let mut seals =
                super::super::recovery::control::ControlSealCursor::from_attempts(attempts.clone());
            while !seals.step(view, publisher, 1024)? {}
            let actual_head = seals
                .latest()?
                .map(|seal| seal.read_envelope(view, publisher).map(|e| e.id))
                .transpose()?;
            ensure!(
                actual_head == policy.as_deref().map(|p| p.selected().id()),
                "control reservation selected head differs from installed authority"
            );
            attempts.allocation_frontiers(policy.as_deref().map(|p| p.selected()))
        })?;
        ensure!(
            publication.id().serial == frontier.next_control_serial
                && publication.id().nonce == frontier.next_attempt_nonce,
            "reserved control attempt does not match actual allocation frontiers"
        );
        let mut carrier_txid = frontier.next_carrier_txid;
        for record in publication.records() {
            let expected = if record.kind()
                == crate::runtime::transaction::persist::gc_control_writer::ControlRecordKind::Seal
            {
                frontier.next_control_txid
            } else {
                let expected = carrier_txid;
                carrier_txid = carrier_txid
                    .checked_add(1)
                    .context("reserved carrier txid overflow")?;
                expected
            };
            ensure!(
                record.txid() == expected,
                "reserved control LP txid frontier changed"
            );
        }
        let cohort = Arc::new(ControlCohortPlan::prepare(publication, &inputs)?);
        for input in &inputs {
            cohort.regions[&input.region].validate_snapshot(
                &input.view,
                input.streams,
                input.entries,
            )?;
        }
        // No durable or allocator mutation has occurred. All claims become
        // usable together only now, while every actual slot remains excluded.
        let mut extent_order = Vec::new();
        for (&region, plan) in &cohort.regions {
            extent_order.extend(plan.successors.iter().map(|claim| (region, *claim)));
        }
        for (&region, plan) in &cohort.regions {
            extent_order
                .extend((plan.successors.len()..plan.claims.len()).map(|claim| (region, claim)));
        }
        let revisions = cohort
            .regions
            .values()
            .map(|p| Ok((p.scope, barrier.revision(p.scope.region)?)))
            .collect::<Result<Vec<_>>>()?;
        let registration = PendingControlRegistration::new(
            cohort.clone(),
            reader.clone(),
            participants,
            &revisions,
        )?;
        barrier.register_control_plan(registration)?;
        Ok(Self {
            barrier: barrier_slot
                .take()
                .expect("validated capture must remain present"),
            reader,
            cohort,
            extent_order,
            next_extent: 0,
            next_record: 0,
            failed: false,
            last_receipt: None,
            seal_stabilized: false,
        })
    }
    pub(crate) fn publication(&self) -> &ControlPublicationPlan {
        &self.cohort.publication
    }
    pub(crate) fn next_extent(&self) -> Option<(ControlScope, ControlExtentClaim)> {
        self.extent_order
            .get(self.next_extent)
            .map(|(region, claim)| {
                let plan = &self.cohort.regions[region];
                (plan.scope, plan.claims[*claim])
            })
    }
    pub(crate) fn records_written(&self) -> usize {
        self.next_record
    }
    pub(crate) fn next_record_scope(&self) -> Option<ControlScope> {
        self.publication()
            .records()
            .get(self.next_record)
            .map(|record| record.scope())
    }
    /// Initializes exactly one preclaimed extent, including its checked
    /// predecessor link. Every region's successor headers are fenced before
    /// carrier/seal extents become eligible. No ordinary allocation is called.
    pub(crate) fn initialize_next_extent(&mut self, writer: ControlRegionWriter<'_>) -> Result<()> {
        ensure!(!self.failed, "control reservation is poisoned");
        let (scope, claim) = self
            .next_extent()
            .context("all reserved extents initialized")?;
        // Registration precedes every possible physical preparation.
        self.failed = true;
        self.note_pending_cursor(true);
        let access = self.barrier.access(scope.region)?;
        let plan = &self.cohort.regions[&scope.region];
        match writer {
            ControlRegionWriter::File(native) => {
                native.initialize_control_extent(&access, plan, claim)?
            }
            ControlRegionWriter::Dax(native) => {
                native.initialize_control_extent(&access, plan, claim)?
            }
        }
        self.next_extent += 1;
        self.failed = false;
        self.note_pending_cursor(false);
        Ok(())
    }
    /// Data and its header are flushed/fenced before the LP; exact LP bytes
    /// are flushed/fenced before publishing and fencing the new entry count.
    /// Only then may the token advance. The immutable plan puts its seal last.
    /// Returned identity is captured from the actual append, not synthesized.
    pub(crate) fn append_next_record(
        &mut self,
        writer: ControlRegionWriter<'_>,
    ) -> Result<NativeLogAppendReceipt> {
        ensure!(!self.failed, "control reservation is poisoned");
        ensure!(
            self.next_extent == self.extent_order.len(),
            "all cohort extents must be initialized before control records"
        );
        let record = self
            .cohort
            .publication
            .records()
            .get(self.next_record)
            .context("all control records written")?;
        let scope = record.scope();
        let geometry = &self.cohort.regions[&scope.region];
        let placement = geometry.records[self.next_record];
        self.failed = true;
        self.note_pending_cursor(true);
        let access = self.barrier.access(scope.region)?;
        let receipt = match writer {
            ControlRegionWriter::File(native) => {
                native.append_control_record(&access, geometry, placement, record)?
            }
            ControlRegionWriter::Dax(native) => {
                native.append_control_record(&access, geometry, placement, record)?
            }
        };
        self.seal_stabilized = false;
        self.last_receipt = Some(receipt);
        self.next_record += 1;
        self.failed = false;
        self.note_pending_cursor(false);
        Ok(receipt)
    }
    /// Kept under exclusion for the caller's selected-head/closure readback.
    /// There is deliberately no public `complete(bool)` or unverified release.
    pub(crate) fn reader(&self) -> &crate::runtime::transaction::persist::GcPageReader {
        &self.reader
    }
}

macro_rules! reserved_native_io {
    ($native:ty) => {
        impl $native {
            fn initialize_control_extent(
                &mut self,
                access: &append_policy::CaptureAccess<'_, '_>,
                plan: &ControlRegionPlan,
                claim: ControlExtentClaim,
            ) -> Result<()> {
                self.initialize_control_extent_with_mode(access, plan, claim, ReservedWriteMode::Initial)
            }
            fn initialize_control_extent_with_mode(
                &mut self, access: &append_policy::CaptureAccess<'_, '_>, plan: &ControlRegionPlan,
                claim: ControlExtentClaim, mode: ReservedWriteMode,
            ) -> Result<()> {
                access.validate_view(&self.view())?;
                let start = claim.start as usize;
                let count = claim.blocks as usize;
                let end = start.checked_add(count).context("reserved extent overflow")?;
                ensure!(start >= reserved_metadata_blocks(self.num_blocks())? && count > 0 && end <= self.num_blocks(), "reserved extent outside allocator payload");
                let (mut state, previous_log, previous_data) = if mode == ReservedWriteMode::Retry {
                    let inputs = retry::extent_inputs(&self.view(), plan, claim, &self.streams, &self.block_entries)?;
                    (inputs.state_before, inputs.previous_log, inputs.previous_data)
                } else {
                let mut metas = self.block_metas.clone();
                for block in start..end {
                    let actual = self.current_block_meta(block as u32)?;
                    ensure!(actual == plan.original_metas[block] && self.block_entries[block].used == 0,
                        "reserved extent no longer matches allocator preimage");
                    metas[block] = actual;
                }
                ensure!(reusable_chunk_generation(&metas, start, count)? == Some(claim.generation), "reserved extent generation changed");
                // Validate any predecessor before changing a single byte.
                let mut state = self.streams.get(&claim.stream).copied().unwrap_or_default();

                let previous_log = if claim.kind == BlockKind::Log {
                    ensure!(state.next_log_block_seq == claim.sequence, "reserved log frontier changed");
                    state.current_log_block_start.map(|block| self.log_block_header(block).map(|h| (block, h))).transpose()?
                } else { None };
                let previous_data = if claim.kind != BlockKind::Log {
                    ensure!(state.next_data_chunk_seq == claim.sequence, "reserved data frontier changed");
                    state.current_data_chunk_start.map(|block| self.data_chunk_header(block).map(|h| (block, h))).transpose()?
                } else { None };
                if let Some((block, h)) = previous_log {
                    let m = self.current_block_meta(block)?;
                    ensure!(m.is_active_or_sealed()? && m.kind()? == BlockKind::Log && m.owner_thread == claim.stream
                        && m.chunk_start == block && m.chunk_blocks == 1 && h.magic == LOG_BLOCK_MAGIC
                        && h.stream_id == claim.stream && h.next_block == NO_NEXT_BLOCK && h.block_seq.checked_add(1) == Some(claim.sequence), "reserved log predecessor changed");
                }
                if let Some((block, h)) = previous_data {
                    let m = self.current_block_meta(block)?;
                    ensure!(m.is_active_or_sealed()? && m.kind()? == claim.kind && m.owner_thread == claim.stream
                        && m.chunk_start == block && h.magic == DATA_CHUNK_MAGIC && h.stream_id == claim.stream
                        && h.next_chunk == NO_NEXT_BLOCK && h.chunk_blocks == m.chunk_blocks
                        && h.chunk_seq.checked_add(1) == Some(claim.sequence), "reserved data predecessor changed");
                }
                    (state, previous_log, previous_data)
                };
                // Retained bytes can contain a valid old header and committed
                // LPs. Make the new empty header durable BEFORE any Active span
                // can reach persistence, so those bytes cannot be reinterpreted
                // using the new allocation's generation. This does not repair
                // partially persisted multi-span activation after a crash.
                let header = if claim.kind == BlockKind::Log {
                    LogBlockHeader { magic: LOG_BLOCK_MAGIC, stream_id: claim.stream, block_seq: claim.sequence, next_block: NO_NEXT_BLOCK, entry_count: 0 }.as_bytes().to_vec()
                } else {
                    DataChunkHeader { magic: DATA_CHUNK_MAGIC, stream_id: claim.stream, chunk_seq: claim.sequence, next_chunk: NO_NEXT_BLOCK, chunk_blocks: claim.blocks, tail_block_delta: 0, tail_in_block: u32::try_from(size_of::<DataChunkHeader>())? }.as_bytes().to_vec()
                };
                {
                    #[cfg(test)]
                    let _io_class = io_measurement::classify(io_measurement::WriteClass::Visibility);
                    self.write_for_capture(access, start * BLOCK_SIZE, &header)?;
                }
                self.flush_for_capture(access, start * BLOCK_SIZE, header.len())?;
                self.fence_for_capture(access)?;
                let meta = BlockMeta::active(claim.kind, claim.generation, claim.stream, claim.start, claim.blocks);
                for block in start..end {
                    {
                        #[cfg(test)]
                        let _io_class = io_measurement::classify(io_measurement::WriteClass::Allocator);
                        self.write_for_capture(access, self.block_meta_offset(block)?, &meta.as_bytes())?;
                    }
                    self.block_metas[block] = meta;
                    self.block_entries[block].used = 1;
                    self.block_entries[block].list_num = ListKind::Used as i16;
                }
                self.flush_for_capture(access, self.block_meta_offset(start)?, count * BlockMeta::BYTE_LEN)?;
                self.fence_for_capture(access)?;
                // The new identity is durable before any old-tail link points
                // at it. Old authority itself remains allocated and readable.
                if let Some((block, mut h)) = previous_log {
                    h.next_block = claim.start;
                    {
                        #[cfg(test)]
                        let _io_class = io_measurement::classify(io_measurement::WriteClass::Visibility);
                        self.write_for_capture(access, block as usize * BLOCK_SIZE, &h.as_bytes())?;
                    }
                    self.flush_for_capture(access, block as usize * BLOCK_SIZE, size_of::<LogBlockHeader>())?;
                    self.fence_for_capture(access)?;
                }
                if let Some((block, mut h)) = previous_data {
                    h.next_chunk = claim.start;
                    {
                        #[cfg(test)]
                        let _io_class = io_measurement::classify(io_measurement::WriteClass::Visibility);
                        self.write_for_capture(access, block as usize * BLOCK_SIZE, &h.as_bytes())?;
                    }
                    self.flush_for_capture(access, block as usize * BLOCK_SIZE, size_of::<DataChunkHeader>())?;
                    self.fence_for_capture(access)?;
                }
                if claim.kind == BlockKind::Log {
                    state.next_log_block_seq = claim.sequence.checked_add(1).context("reserved log sequence exhausted")?;
                    state.current_log_block_start = Some(claim.start);
                } else {
                    state.next_data_chunk_seq = claim.sequence.checked_add(1).context("reserved data sequence exhausted")?;
                    state.current_data_chunk_start = Some(claim.start);
                }
                self.streams.insert(claim.stream, state);
                Ok(())
            }
            fn append_control_record(
                &mut self,
                access: &append_policy::CaptureAccess<'_, '_>,
                plan: &ControlRegionPlan,
                at: ControlRecordPlacement,
                record: &crate::runtime::transaction::persist::gc_control_writer::ControlPlannedRecord,
            ) -> Result<NativeLogAppendReceipt> {
                self.append_control_record_with_mode(access, plan, at, record, ReservedWriteMode::Initial)
            }
            fn append_control_record_with_mode(
                &mut self, access: &append_policy::CaptureAccess<'_, '_>, plan: &ControlRegionPlan,
                at: ControlRecordPlacement,
                record: &crate::runtime::transaction::persist::gc_control_writer::ControlPlannedRecord,
                mode: ReservedWriteMode,
            ) -> Result<NativeLogAppendReceipt> {
                access.validate_view(&self.view())?;
                let data = plan.claims[at.data_claim];
                let log = plan.claims[at.log_claim];
                ensure!(data.stream == record.data_stream() && log.stream == record.stream(), "reserved record stream mismatch");
                let (mut dh, mut lh) = if mode == ReservedWriteMode::Retry {
                    retry::record_headers(&self.view(), plan, at, record)?
                } else {
                for claim in [data, log] {
                    let expected = BlockMeta::active(claim.kind, claim.generation, claim.stream, claim.start, claim.blocks);
                    for block in claim.start..claim.start.checked_add(claim.blocks).context("reserved span overflow")? {
                        ensure!(self.current_block_meta(block)? == expected, "reserved record allocation changed");
                    }
                }
                let dh = self.data_chunk_header(data.start)?;
                let tail = dh.tail_block_delta as usize * BLOCK_SIZE + dh.tail_in_block as usize;
                let lh = self.log_block_header(log.start)?;
                ensure!(dh.magic == DATA_CHUNK_MAGIC && dh.stream_id == data.stream && dh.chunk_seq == data.sequence && dh.chunk_blocks == data.blocks && tail == at.data_offset,
                    "reserved record data tail changed");
                ensure!(lh.magic == LOG_BLOCK_MAGIC && lh.stream_id == log.stream && lh.block_seq == log.sequence && lh.entry_count == at.log_entry,
                    "reserved record LP position changed");
                    (dh, lh)
                };
                let end = at.data_offset.checked_add(record.encoded_data().len()).context("reserved data offset overflow")?;
                ensure!(end <= data.blocks as usize * BLOCK_SIZE, "reserved record exceeds its extent");
                {
                    #[cfg(test)]
                    let _io_class = io_measurement::classify(io_measurement::WriteClass::RecordAppend);
                    self.write_for_capture(access, data.start as usize * BLOCK_SIZE + at.data_offset, record.encoded_data())?;
                }
                dh.tail_block_delta = u32::try_from(end / BLOCK_SIZE)?;
                dh.tail_in_block = u32::try_from(end % BLOCK_SIZE)?;
                {
                    #[cfg(test)]
                    let _io_class = io_measurement::classify(io_measurement::WriteClass::Visibility);
                    self.write_for_capture(access, data.start as usize * BLOCK_SIZE, &dh.as_bytes())?;
                }
                self.flush_for_capture(access, data.start as usize * BLOCK_SIZE, data.blocks as usize * BLOCK_SIZE)?;
                self.fence_for_capture(access)?;
                let lp = record.lp_metadata();
                let mut entry = TxLogEntry::new(lp.logical_id(), lp.version(), lp.tx_meta(), data.start.checked_add(u32::try_from(at.data_offset / BLOCK_SIZE)?).context("reserved data block overflow")?, u32::try_from(at.data_offset % BLOCK_SIZE)?);
                entry.set_role(lp.role());
                entry.set_data_block_generation(data.generation)?;
                entry.seal_crc32();
                let offset = log.start as usize * BLOCK_SIZE + size_of::<LogBlockHeader>() + at.log_entry as usize * size_of::<TxLogEntry>();
                {
                    #[cfg(test)]
                    let _io_class = io_measurement::classify(io_measurement::WriteClass::LogAppend);
                    self.write_for_capture(access, offset, &encode_tx_log_entry(entry))?;
                }
                // Reused slots can still contain CRC-valid committed LPs.
                // Persist the exact replacement before making the slot visible
                // through entry_count; one shared LP/count fence is insufficient.
                self.flush_for_capture(access, offset, size_of::<TxLogEntry>())?;
                self.fence_for_capture(access)?;
                lh.entry_count = at.log_entry.checked_add(1).context("reserved LP count overflow")?;
                {
                    #[cfg(test)]
                    let _io_class = io_measurement::classify(io_measurement::WriteClass::Visibility);
                    self.write_for_capture(access, log.start as usize * BLOCK_SIZE, &lh.as_bytes())?;
                }
                let receipt = NativeLogAppendReceipt::capture(&self.view(), log.stream, log.start, entry)?;
                self.flush_for_capture(access, log.start as usize * BLOCK_SIZE, size_of::<LogBlockHeader>())?;
                self.fence_for_capture(access)?;
                Ok(receipt)
            }
        }
    };
}
reserved_native_io!(FileBackedMemoryBlockRegion);
reserved_native_io!(DaxPmemBlockRegion);

/// Selected readback evidence, never constructible from a completion boolean.
pub(crate) struct VerifiedControlPublication<'gc> {
    pub(super) reservation: ControlReservation<'gc>,
    pub(super) selected: Arc<ValidatedControlBundle>,
}
impl<'gc> ControlReservation<'gc> {
    /// Also accepts a lost acknowledgement: the exact reserved LP is read back,
    /// not reconstructed as an append receipt. Any error keeps capture pending.
    pub(crate) fn verify_finish(
        slot: &mut Option<Self>,
    ) -> Result<VerifiedControlPublication<'gc>> {
        let reservation = slot
            .as_ref()
            .context("control reservation already consumed")?;
        reservation.barrier.validate_reader(&reservation.reader)?;
        reservation
            .barrier
            .validate_control_plan(&reservation.cohort)?;
        ensure!(
            (!reservation.failed
                && reservation.next_record == reservation.publication().records().len())
                || reservation.seal_stabilized,
            "uncertain final control seal requires exact durability stabilization"
        );
        ensure!(
            reservation.next_extent == reservation.extent_order.len(),
            "control extents incomplete"
        );
        let ordinal = reservation
            .publication()
            .records()
            .len()
            .checked_sub(1)
            .context("control plan lacks seal")?;
        let record = &reservation.publication().records()[ordinal];
        ensure!(
            record.kind()
                == crate::runtime::transaction::persist::gc_control_writer::ControlRecordKind::Seal,
            "last planned control record is not seal"
        );
        let publisher = record.scope().region;
        let geometry = &reservation.cohort.regions[&publisher];
        let at = geometry.records[ordinal];
        let log = geometry.claims[at.log_claim];
        let data = geometry.claims[at.data_claim];
        let lp = record.lp_metadata();
        let mut expected = TxLogEntry::new(
            lp.logical_id(),
            lp.version(),
            lp.tx_meta(),
            data.start
                .checked_add(u32::try_from(at.data_offset / BLOCK_SIZE)?)
                .context("seal data address overflow")?,
            u32::try_from(at.data_offset % BLOCK_SIZE)?,
        );
        expected.set_role(lp.role());
        expected.set_data_block_generation(data.generation)?;
        expected.seal_crc32();
        reservation.reader.with_region_view(publisher, |view| {
            let inventory =
                super::super::recovery::control::PhysicalInventory::scan(view, publisher)?;
            let mut cursor =
                super::super::recovery::control::attempts::ControlAttemptCursor::default();
            while !cursor.step(view, &inventory, 256)? {}
            let mut seals =
                super::super::recovery::control::ControlSealCursor::from_attempts(cursor.finish()?);
            while !seals.step(view, publisher, 256)? {}
            let seal = seals
                .latest()?
                .context("expected final control seal is not selected")?;
            let position = seal.position();
            ensure!(
                position.block == log.start
                    && position.generation == log.generation
                    && position.sequence == log.sequence
                    && position.entry == at.log_entry
                    && position.stream == log.stream
                    && seal.entry() == expected,
                "selected final control LP differs from reserved physical plan"
            );
            ensure!(
                seal.read_envelope(view, publisher)? == *reservation.publication().envelope(),
                "selected control envelope differs from expected publication"
            );
            if !reservation.failed
                && reservation.next_record == reservation.publication().records().len()
            {
                let receipt = reservation
                    .last_receipt
                    .context("acknowledged seal lacks actual append receipt")?;
                receipt.validate_current(view)?;
                ensure!(
                    receipt.block() == position.block
                        && receipt.generation() == position.generation
                        && receipt.sequence() == position.sequence
                        && receipt.entry() == position.entry
                        && receipt.stream() == position.stream
                        && receipt.preimage() == expected,
                    "actual final append receipt differs from selected control LP"
                );
            }
            Ok(())
        })?;
        let selected = Arc::new(
            ValidatedControlBundle::read_selected(&reservation.reader, publisher)?
                .context("expected control publication absent from readback")?,
        );
        ensure!(
            selected.envelope() == reservation.publication().envelope(),
            "semantic selected envelope changed"
        );
        Ok(VerifiedControlPublication {
            reservation: slot
                .take()
                .expect("validated reservation must remain present"),
            selected,
        })
    }
}
impl<'gc> VerifiedControlPublication<'gc> {
    pub(crate) fn selected(&self) -> &ValidatedControlBundle {
        &self.selected
    }
    pub(crate) fn prepare_install<'a>(
        slot: &mut Option<Self>,
        writers: Vec<ControlRegionWriter<'a>>,
    ) -> Result<append_policy::PreparedControlInstall<'gc, 'a>> {
        let verified = slot
            .as_ref()
            .context("verified control publication already consumed")?;
        let parts = append_policy::PreparedControlInstall::prepare_parts(
            &verified.reservation.barrier,
            &verified.reservation.reader,
            verified.selected.clone(),
            writers,
        )?;
        let verified = slot
            .take()
            .expect("validated publication must remain present");
        Ok(append_policy::PreparedControlInstall::from_parts(
            verified, parts,
        ))
    }
}

#[cfg(test)]
mod verification_tests;

#[cfg(test)]
std::thread_local! { static SEAL_STABILIZE_FAULT: core::cell::Cell<Option<bool>> = const { core::cell::Cell::new(None) }; }
impl ControlReservation<'_> {
    /// One bounded persistence operation for an uncertain final count fence.
    /// Visibility of the expected count implies the native data/LP fences ran
    /// first; it does not prove the count itself survived a failed final fence.
    pub(crate) fn stabilize_final_seal(&mut self, writer: ControlRegionWriter<'_>) -> Result<()> {
        self.barrier.validate_reader(&self.reader)?;
        ensure!(
            self.next_extent == self.extent_order.len(),
            "control extents incomplete"
        );
        let ordinal = self
            .publication()
            .records()
            .len()
            .checked_sub(1)
            .context("control plan lacks final seal")?;
        let record = &self.publication().records()[ordinal];
        ensure!(
            record.kind()
                == crate::runtime::transaction::persist::gc_control_writer::ControlRecordKind::Seal,
            "final planned record is not seal"
        );
        let scope = record.scope();
        let plan = &self.cohort.regions[&scope.region];
        let at = plan.records[ordinal];
        let log = plan.claims[at.log_claim];
        let data = plan.claims[at.data_claim];
        let lp = record.lp_metadata();
        let mut expected = TxLogEntry::new(
            lp.logical_id(),
            lp.version(),
            lp.tx_meta(),
            data.start
                .checked_add(u32::try_from(at.data_offset / BLOCK_SIZE)?)
                .context("seal data address overflow")?,
            u32::try_from(at.data_offset % BLOCK_SIZE)?,
        );
        expected.set_role(lp.role());
        expected.set_data_block_generation(data.generation)?;
        expected.seal_crc32();
        self.reader.with_region_view(scope.region, |view| {
            for claim in [log, data] {
                let expected = BlockMeta::active(
                    claim.kind,
                    claim.generation,
                    claim.stream,
                    claim.start,
                    claim.blocks,
                );
                for block in claim.start
                    ..claim
                        .start
                        .checked_add(claim.blocks)
                        .context("seal span overflow")?
                {
                    ensure!(
                        view.block_meta(block)? == expected,
                        "seal stabilization allocation changed"
                    );
                }
            }
            let header = view.log_block_header(log.start)?;
            ensure!(
                header.magic == LOG_BLOCK_MAGIC
                    && header.stream_id == log.stream
                    && header.block_seq == log.sequence
                    && header.next_block == NO_NEXT_BLOCK
                    && header.entry_count
                        == at
                            .log_entry
                            .checked_add(1)
                            .context("seal entry count overflow")?
                    && view.log_block_entry(log.start, at.log_entry)? == expected,
                "seal stabilization LP differs from exact reserved publication"
            );
            let header = view.data_chunk_header(data.start)?;
            ensure!(
                header.magic == DATA_CHUNK_MAGIC
                    && header.stream_id == data.stream
                    && header.chunk_seq == data.sequence
                    && header.chunk_blocks == data.blocks,
                "seal stabilization data header changed"
            );
            let offset = (data.start as usize)
                .checked_mul(BLOCK_SIZE)
                .and_then(|x| x.checked_add(at.data_offset))
                .context("seal offset overflow")?;
            view.with_mapped_slice(offset, record.encoded_data().len(), &mut |bytes| {
                ensure!(
                    bytes == record.encoded_data(),
                    "seal stabilization expected envelope bytes differ"
                );
                Ok(())
            })
        })?;
        let access = self.barrier.access(scope.region)?;
        let view = match &writer {
            ControlRegionWriter::File(n) => n.view(),
            ControlRegionWriter::Dax(n) => n.view(),
        };
        access.validate_view(&view)?;
        self.seal_stabilized = false;
        #[cfg(test)]
        let fault = SEAL_STABILIZE_FAULT.with(|f| f.take());
        #[cfg(test)]
        ensure!(
            fault != Some(false),
            "injected stabilization failure before flush"
        );
        let offset = (log.start as usize)
            .checked_mul(BLOCK_SIZE)
            .context("seal header offset overflow")?;
        match writer {
            ControlRegionWriter::File(n) => {
                n.flush_for_capture(&access, offset, size_of::<LogBlockHeader>())?;
                #[cfg(test)]
                ensure!(
                    fault != Some(true),
                    "injected stabilization failure after flush"
                );
                n.fence_for_capture(&access)?;
            }
            ControlRegionWriter::Dax(n) => {
                n.flush_for_capture(&access, offset, size_of::<LogBlockHeader>())?;
                #[cfg(test)]
                ensure!(
                    fault != Some(true),
                    "injected stabilization failure after flush"
                );
                n.fence_for_capture(&access)?;
            }
        }
        self.seal_stabilized = true;
        Ok(())
    }
}

impl ControlReservation<'_> {
    fn note_pending_cursor(&self, in_flight: bool) {
        self.barrier.note_control_cursor(PendingCursorHint {
            next_extent: self.next_extent,
            next_record: self.next_record,
            in_flight,
        });
    }
}
