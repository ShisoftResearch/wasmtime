//! Complete physical stream metadata for quiescent control capture.
//!
//! Unlike ordinary recovery discovery, this retains every maintenance log and
//! data header. It reads no object bodies and establishes no commit authority.
//! The caller holds admission closed and keeps the view stable through capture.
//! This is a synchronous O(region metadata) scan with growing RAM structures.

#[cfg(test)]
use super::super::committed_scan::CommittedScanEvent;
use super::super::committed_scan::{
    CommittedStreamCursor, IndexedLogBlock, RecoveryLogIndex, ScanStatus,
};
use super::super::*;
use crate::runtime::transaction::persist::gc_control::ControlScope;

mod cursor;
pub(crate) use cursor::{PhysicalInventoryCursor, PhysicalInventoryProgress};
mod endpoints;
pub(crate) use endpoints::{FinalCaptureEndpoints, FinalCaptureEndpointsCursor};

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
    fn resident_block_at(&self, ordinal: usize) -> Result<Option<IndexedLogBlock>> {
        Ok(self.logs.get(ordinal).copied())
    }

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
    #[cfg(test)]
    pub(crate) fn untrimmed_boundary(
        &self,
        view: &BlockRegionBackendView<'_>,
        stream: u32,
    ) -> Result<(Option<closed_cuts::ClosedLogPosition>, u64)> {
        self.boundary_after(view, stream, None)
    }

    /// Strictly capture only entries after previously validated authority.
    /// Returns the last closed position and the number of NEW commits. The
    /// caller adds its previous cumulative count with checked arithmetic. With
    /// no new final LP, the previous boundary remains unchanged. An absent
    /// physical stream requires a certified empty frontier; it is never genesis
    /// inferred from the disappearance of history.
    #[cfg(test)]
    pub(crate) fn boundary_after(
        &self,
        view: &BlockRegionBackendView<'_>,
        stream: u32,
        start: Option<&super::CertifiedStreamStart>,
    ) -> Result<(Option<closed_cuts::ClosedLogPosition>, u64)> {
        let incarnation = view.storage_incarnation()?;
        ensure!(
            incarnation.high == self.scope.incarnation_high
                && incarnation.low == self.scope.incarnation_low,
            "capture inventory incarnation changed"
        );
        let empty = PhysicalStream::default();
        let index = match self.streams.get(&stream) {
            Some(index) => index,
            None if start.is_some() => &empty,
            None => bail!("stream absent from capture inventory"),
        };
        let mut scan = match start {
            Some(start) => {
                ensure!(
                    start.closed().stream == stream,
                    "capture start stream mismatch"
                );
                CommittedStreamCursor::from_certified_start(view, self.scope.region, index, start)?
            }
            None => {
                ensure!(
                    index.logs.first().is_none_or(|log| log.sequence == 0),
                    "capture requires previous authority for a removed prefix"
                );
                CommittedStreamCursor::new(incarnation, stream)
            }
        }
        .require_complete_transactions();
        let mut boundary = start.map(|start| start.closed());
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
        // One block-table read per scan: this runs on every publication
        // bootstrap, i.e. on every commit, under the cohort operation locks.
        let metas = view.block_metas()?;
        ensure!(
            metas.len() == view.num_blocks(),
            "capture block table length mismatch"
        );
        let mut at = 0usize;
        while at < view.num_blocks() {
            let block = u32::try_from(at).context("capture block index overflow")?;
            let meta = metas[at];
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
                let other = metas[span];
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
                BlockKind::ObjectData | BlockKind::LinearUndo | BlockKind::RedoLog => {
                    let header = view.data_chunk_header(block)?;
                    let tag = header.stream_id & 0xc000_0000;
                    ensure!(
                        header.magic == DATA_CHUNK_MAGIC
                            && header.stream_id == meta.owner_thread
                            && header.chunk_blocks == meta.chunk_blocks
                            && ((meta.kind()? == BlockKind::ObjectData && tag == 0x4000_0000)
                                || (meta.kind()? == BlockKind::LinearUndo && tag == 0x8000_0000)
                                || (meta.kind()? == BlockKind::RedoLog && tag == 0xc000_0000)),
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

/// Validate a selected raw endpoint against all surviving metadata. Absence of
/// covered bytes is permitted only by the caller's selected-bundle capability.
/// No provisional entry is converted to a committed transaction.
pub(super) fn validate_endpoint(
    view: &BlockRegionBackendView<'_>,
    scope: ControlScope,
    stream: u32,
    physical: &PhysicalStream,
    endpoint: &crate::runtime::transaction::persist::gc_control::CapturedEndpoint,
    resume: Option<crate::runtime::transaction::persist::gc_control::MaintenanceResume>,
) -> Result<()> {
    use crate::runtime::transaction::persist::gc_control::MaintenanceResume;
    let inc = view.storage_incarnation()?;
    ensure!(
        inc.high == scope.incarnation_high && inc.low == scope.incarnation_low,
        "endpoint scope changed"
    );
    let mut tail_previous: Option<u32> = None;
    let mut required_found = false;
    for b in &physical.logs {
        let meta = view.block_meta(b.block)?;
        let h = view.log_block_header(b.block)?;
        ensure!(
            meta.is_active_or_sealed()?
                && meta.kind()? == BlockKind::Log
                && meta.owner_thread == stream
                && meta.generation == b.generation
                && meta.chunk_start == b.block
                && meta.chunk_blocks == 1
                && h.magic == LOG_BLOCK_MAGIC
                && h.stream_id == stream
                && h.block_seq == b.sequence,
            "selected endpoint log identity changed"
        );
        let capacity = view
            .block_size()
            .checked_sub(size_of::<super::super::super::durable_log::LogBlockHeader>())
            .context("endpoint log header exceeds block")?
            / size_of::<TxLogEntry>();
        ensure!(
            h.entry_count as usize <= capacity,
            "endpoint entry count exceeds block"
        );
        let covered = b.sequence < endpoint.next_log_sequence;
        if covered {
            let end = endpoint
                .last_log
                .context("log exists below unallocated endpoint")?;
            if b.sequence == end.sequence {
                ensure!(
                    b.block == end.block
                        && b.generation == end.generation
                        && h.entry_count == end.entry,
                    "captured raw endpoint changed"
                );
            }
        } else {
            let resume = resume.context("abandoned stream has a future writer")?;
            if let Some(prev) = tail_previous {
                ensure!(
                    Some(b.sequence) == prev.checked_add(1),
                    "maintenance tail sequence gap"
                );
            } else {
                ensure!(
                    b.sequence == endpoint.next_log_sequence,
                    "maintenance tail missing initial successor"
                );
            }
            if let MaintenanceResume::RequiredTail(p) = resume {
                if b.sequence == p.sequence {
                    ensure!(
                        b.block == p.block && b.generation == p.generation,
                        "maintenance successor reused"
                    );
                    required_found = true;
                }
            }
            tail_previous = Some(b.sequence);
        }
        for i in 0..h.entry_count {
            let e = view.log_block_entry(b.block, i)?;
            #[cfg(test)]
            crate::runtime::transaction::recovery_measurement::native(|n, valid| {
                crate::runtime::transaction::recovery_measurement::increment(
                    &mut n.endpoint_entry_visits,
                    valid,
                )
            });
            ensure!(e.validate_crc32(), "endpoint log CRC mismatch");
            e.role()?;
            if covered {
                ensure!(
                    (e.tx_meta >> 1) < endpoint.next_txid,
                    "endpoint txid floor omits observed attempt"
                );
            }
        }
    }
    if matches!(resume, Some(MaintenanceResume::RequiredTail(_))) {
        ensure!(required_found, "required maintenance successor missing");
    }
    if resume.is_none() {
        ensure!(
            physical.next_object_sequence <= endpoint.next_object_data_sequence
                && physical.next_undo_sequence <= endpoint.next_undo_data_sequence,
            "abandoned stream has new data allocation"
        );
    }
    Ok(())
}

/// Producer observation, NOT a class-completeness or rollback-discharge proof.
/// Entries are classified by the shared strict metadata reader; only one
/// transaction's metadata is buffered by that reader at a time.
#[derive(Debug)]
pub(crate) struct ObservedCaptureEndpoint {
    pub(crate) endpoint: crate::runtime::transaction::persist::gc_control::CapturedEndpoint,
    pub(crate) last_committed:
        Option<crate::runtime::transaction::persist::gc_control::CommittedBoundary>,
    pub(crate) uncommitted_transactions: u64,
    pub(crate) previous_discharge:
        Option<crate::runtime::transaction::persist::gc_control::ControlBatchId>,
}
impl PhysicalInventory {
    pub(crate) fn observe_capture_endpoint(
        &self,
        view: &BlockRegionBackendView<'_>,
        stream: u32,
        selected: Option<&super::semantic::ValidatedControlBundle>,
    ) -> Result<ObservedCaptureEndpoint> {
        use crate::runtime::transaction::persist::gc_control::{
            CapturedEndpoint, CapturedStreamState, CommittedBoundary, ControlLogPosition,
        };
        let inc = view.storage_incarnation()?;
        ensure!(
            inc.high == self.scope.incarnation_high && inc.low == self.scope.incarnation_low,
            "capture observation scope changed"
        );
        let empty = PhysicalStream::default();
        let physical = self.streams.get(&stream).unwrap_or(&empty);
        let captured = selected.and_then(|b| {
            b.streams()
                .find(|s| s.scope == self.scope && s.stream == stream)
        });
        let mut last_committed = captured.and_then(|s| match &s.state {
            CapturedStreamState::Closed(c) => Some(CommittedBoundary {
                position: c.closed,
                txid: c.final_txid,
            }),
            CapturedStreamState::Abandoned(a) => a.last_committed,
            _ => None,
        });
        let mut endpoint = CapturedEndpoint {
            last_log: captured.and_then(|s| match &s.state {
                CapturedStreamState::Closed(c) => Some(c.closed),
                _ => s.state.endpoint().and_then(|e| e.last_log),
            }),
            next_log_sequence: physical.next_log_sequence,
            next_object_data_sequence: physical.next_object_sequence,
            next_undo_data_sequence: physical.next_undo_sequence,
            application_commits: captured.map_or(0, |s| s.state.application_commits()),
            next_txid: captured.map_or(1, |s| s.state.next_txid_floor()),
        };
        if let Some(s) = captured {
            let (object, undo) = s.state.data_floors();
            endpoint.next_object_data_sequence = endpoint.next_object_data_sequence.max(object);
            endpoint.next_undo_data_sequence = endpoint.next_undo_data_sequence.max(undo);
            let floor=match &s.state {
                CapturedStreamState::Closed(c)=>match c.resume {crate::runtime::transaction::persist::gc_control::ControlResume::RetainedBoundary(p)=>p.sequence+1,crate::runtime::transaction::persist::gc_control::ControlResume::RetiredThroughBlock{first_retained}=>first_retained.sequence,crate::runtime::transaction::persist::gc_control::ControlResume::FullyRetiredEmpty{next_log_sequence}=>next_log_sequence},
                CapturedStreamState::GenesisRetained{next_log_sequence,..}=>*next_log_sequence,
                _=>s.state.endpoint().unwrap().next_log_sequence,
            };
            endpoint.next_log_sequence = endpoint.next_log_sequence.max(floor);
        }
        let cursor = if let Some(bundle) = selected {
            bundle.validate_inventory(view, self)?;
            let plan = bundle
                .replay_stream(self.scope, stream)?
                .context("capture observation missing selected stream")?;
            plan.validate_selected(bundle, view)?;
            if plan.is_discharged() {
                let s = captured.context("discharged observation lacks capture")?;
                return Ok(ObservedCaptureEndpoint {
                    endpoint: s.state.endpoint().unwrap().clone(),
                    last_committed,
                    uncommitted_transactions: 0,
                    previous_discharge: Some(bundle.id()),
                });
            }
            if crate::runtime::vm::block_region::is_application_log_stream(stream)
                || stream == crate::runtime::transaction::GC_RELOCATION_STREAM
            {
                plan.cursor(bundle, view)?
            } else if let Some(start) = plan.maintenance_start(bundle, view)? {
                CommittedStreamCursor::from_certified_prefix(
                    view,
                    self.scope.region,
                    physical,
                    &start,
                )?
            } else {
                CommittedStreamCursor::new(inc, stream)
            }
        } else {
            ensure!(
                self.streams.contains_key(&stream),
                "unselected capture stream is not physically inventoried"
            );
            ensure!(
                physical.logs.first().is_none_or(|b| b.sequence == 0)
                    && physical
                        .logs
                        .windows(2)
                        .all(|p| p[0].sequence.checked_add(1) == Some(p[1].sequence)),
                "raw capture history is not untrimmed"
            );
            CommittedStreamCursor::new(inc, stream)
        };
        let mut uncommitted_transactions = 0u64;
        cursor.classify_transactions(view, physical, &mut |txn| {
            endpoint.next_txid = endpoint
                .next_txid
                .max(txn.txid.checked_add(1).context("capture txid exhausted")?);
            if let Some(p) = txn.final_lp {
                if crate::runtime::vm::block_region::is_application_log_stream(stream) {
                    endpoint.application_commits = endpoint
                        .application_commits
                        .checked_add(1)
                        .context("capture application count exhausted")?;
                    last_committed = Some(CommittedBoundary {
                        position: ControlLogPosition {
                            block: p.block,
                            generation: p.generation,
                            sequence: p.sequence,
                            entry: p
                                .entry
                                .checked_add(1)
                                .context("capture final entry exhausted")?,
                        },
                        txid: txn.txid,
                    });
                }
            } else {
                uncommitted_transactions = uncommitted_transactions
                    .checked_add(1)
                    .context("capture abandoned count exhausted")?;
            }
            Ok(())
        })?;
        if let Some(b) = physical.logs.last() {
            endpoint.last_log = Some(ControlLogPosition {
                block: b.block,
                generation: b.generation,
                sequence: b.sequence,
                entry: view.log_block_header(b.block)?.entry_count,
            });
        }
        Ok(ObservedCaptureEndpoint {
            endpoint,
            last_committed,
            uncommitted_transactions,
            previous_discharge: None,
        })
    }
}

impl PhysicalInventory {
    /// Observe fresh attempt floors using this already captured physical index.
    /// No second discovery pass, body reads, reservations, or authority minting.
    /// Caller keeps the view stable; selected inventory membership is rechecked.
    pub(crate) fn observe_control_frontiers(
        &self,
        view: &BlockRegionBackendView<'_>,
        selected: Option<&super::semantic::ValidatedControlBundle>,
    ) -> Result<super::attempts::ControlAllocationFrontiers> {
        if let Some(bundle) = selected {
            bundle.validate_inventory(view, self)?;
        }
        let mut scan = super::attempts::ControlAttemptCursor::default();
        while !scan.step(view, self, 256)? {}
        let attempts = scan.finish()?;
        if let Some(bundle) = selected {
            bundle.validate_inventory(view, self)?;
        }
        attempts.allocation_frontiers(selected)
    }
}
