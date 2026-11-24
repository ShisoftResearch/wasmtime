//! Bounded transaction scanning before winner reduction.
//!
//! One stream has at most one contiguous transaction in flight in this log
//! format. A change of txid abandons the preceding provisional transaction.
//! Scanning first finds the final LP, then rereads entries without retaining a
//! transaction-sized vector. Consumers must publish effects only at `Commit`.
//! A step error invalidates the cursor and any incomplete consumer transaction.
//! The region and index must remain stable during a scan; retry an unresolved
//! tail after the writer has resolved it under the store's admission barrier.

use super::super::durable_log::{LogBlockHeader, StorageIncarnation};
use super::control::semantic::CertifiedPrefixStart;
use super::control::{CertifiedResume, CertifiedStreamStart};
use super::*;
use crate::runtime::transaction::persist::gc_control::MaintenanceResume;

mod certified_builder;
pub(crate) use certified_builder::CertifiedReplayCursorBuilder;
mod raw;
pub(crate) use raw::{
    PhysicalLogEntryCursor, RawClassifiedEntry, RawTransactionBoundary, RawTransactionCursor,
};
mod ranged;
pub(crate) use ranged::RangedScanProgress;

/// An address at a transaction boundary, not a count or a raw append frontier.
/// `entry` may equal the block's entry count (the boundary after its last LP).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ReplayPosition {
    pub(crate) incarnation: StorageIncarnation,
    pub(crate) stream: u32,
    pub(crate) block: u32,
    pub(crate) generation: u32,
    pub(crate) sequence: u32,
    pub(crate) entry: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct IndexedLogBlock {
    pub(crate) block: u32,
    pub(crate) generation: u32,
    pub(crate) sequence: u32,
}

/// A storage-backed index can supply one block descriptor at a time. Calls must
/// be bounded; the existing vector adapter below is a compatibility caller.
pub(crate) trait RecoveryLogIndex {
    fn block_at(
        &self,
        region: &BlockRegionBackendView<'_>,
        ordinal: usize,
    ) -> Result<Option<IndexedLogBlock>>;

    /// Resident descriptor lookup with no physical I/O or decoding. Ranged
    /// readers require this route so adapter header reads cannot escape their
    /// byte accounting. Storage-backed adapters must stage discovery first.
    fn resident_block_at(&self, _ordinal: usize) -> Result<Option<IndexedLogBlock>> {
        bail!("ranged replay requires a resident log index")
    }
}

impl RecoveryLogIndex for RecoveredStream {
    fn block_at(
        &self,
        region: &BlockRegionBackendView<'_>,
        ordinal: usize,
    ) -> Result<Option<IndexedLogBlock>> {
        self.log_blocks
            .get(ordinal)
            .map(|&block| {
                Ok(IndexedLogBlock {
                    block,
                    generation: region.block_meta(block)?.generation,
                    sequence: region.log_block_header(block)?.block_seq,
                })
            })
            .transpose()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ReadCursor {
    ordinal: usize,
    entry: u32,
    previous_sequence: Option<u32>,
    previous_block: Option<u32>,
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    start: ReadCursor,
    position: ReplayPosition,
    txid: u32,
}

#[derive(Clone, Copy, Debug)]
struct Emitting {
    read: ReadCursor,
    end: ReadCursor,
    after: ReplayPosition,
    txid: u32,
    began: bool,
    final_lp: ReplayPosition,
    ordinal: u64,
    #[cfg(test)]
    application: bool,
}

/// Ordinary publication provenance, known before emitting any transaction
/// entries. The ordinal counts all log entries in the committed transaction,
/// including nonobject entries, and is independent of replay slice size.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CommittedPublicationIdentity {
    pub(crate) txid: u32,
    pub(crate) final_lp: ReplayPosition,
    pub(crate) ordinal: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum CommittedScanEvent {
    Begin {
        txid: u32,
        start: ReplayPosition,
    },
    Entry {
        entry: TxLogEntry,
        position: ReplayPosition,
        publication: CommittedPublicationIdentity,
    },
    Commit {
        txid: u32,
        after: ReplayPosition,
    },
}

/// Raw transaction classification for recovery/rollback preparation. This is
/// not a committed-publication witness and cannot construct an ordinary origin.
/// Entries are resident metadata; callers have no constant-memory guarantee.
#[derive(Debug)]
pub(crate) struct ClassifiedTransaction {
    pub(crate) txid: u32,
    pub(crate) entries: Vec<(TxLogEntry, ReplayPosition)>,
    pub(crate) final_lp: Option<ReplayPosition>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ScanStatus {
    More,
    Exhausted,
    AwaitingCommit,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ScanProgress {
    /// Includes block transitions and begin/commit events, not just entries.
    pub(crate) operations: usize,
    pub(crate) status: ScanStatus,
}

/// O(1) internal memory, irrespective of transaction or history length. Each
/// operation does constant-size header/metadata/entry I/O or emits one event.
/// The external index and callback have their own budgets and storage costs.
#[derive(Debug)]
pub(crate) struct CommittedStreamCursor {
    incarnation: StorageIncarnation,
    stream: u32,
    read: ReadCursor,
    pending: Option<Pending>,
    emitting: Option<Emitting>,
    safe_position: Option<ReplayPosition>,
    initial_boundary: Option<ReplayPosition>,
    certified_start: Option<CertifiedStreamStart>,
    certified_prefix: Option<CertifiedPrefixStart>,
    initial_certified_start: Option<CertifiedStreamStart>,
    poisoned: bool,
    reject_abandoned: bool,
    ranged_read: Option<ranged::StagedRead>,
}

enum ReadResult {
    Entry(TxLogEntry, ReplayPosition),
    BlockEnd,
    End,
}

impl CommittedStreamCursor {
    pub(crate) fn new(incarnation: StorageIncarnation, stream: u32) -> Self {
        #[cfg(test)]
        crate::runtime::transaction::recovery_measurement::native(|n, valid| {
            crate::runtime::transaction::recovery_measurement::increment(
                &mut n.cursor_instances,
                valid,
            )
        });
        Self {
            incarnation,
            stream,
            read: ReadCursor {
                ordinal: 0,
                entry: 0,
                previous_sequence: None,
                previous_block: None,
            },
            pending: None,
            emitting: None,
            safe_position: None,
            initial_boundary: None,
            certified_start: None,
            certified_prefix: None,
            initial_certified_start: None,
            poisoned: false,
            reject_abandoned: false,
            ranged_read: None,
        }
    }

    /// Strengthen a metadata scan for capture. Ordinary replay can skip an
    /// abandoned provisional transaction; a capture has no durable rollback
    /// discharge and must not include it in a new covered prefix. This changes
    /// no commit eligibility and grants no prefix or retirement authority.
    pub(crate) fn require_complete_transactions(mut self) -> Self {
        self.reject_abandoned = true;
        self
    }

    /// `boundary` must be a closed transaction position certified by a durable
    /// manifest, or a previously returned `safe_position`. Never pass a raw
    /// append offset here. The caller validates the storage incarnation against
    /// the backend before constructing the cursor. Ordinals refer to this index.
    #[cfg(test)]
    pub(crate) fn from_boundary(
        incarnation: StorageIncarnation,
        stream: u32,
        ordinal: usize,
        boundary: ReplayPosition,
    ) -> Result<Self> {
        ensure!(
            boundary.incarnation == incarnation && boundary.stream == stream,
            "replay boundary storage or stream identity mismatch"
        );
        let mut cursor = Self::new(incarnation, stream);
        cursor.read.ordinal = ordinal;
        cursor.read.entry = boundary.entry;
        cursor.initial_boundary = Some(boundary);
        cursor.safe_position = Some(boundary);
        Ok(cursor)
    }

    /// Bind an actual prepared scanner to its copy-context adapter, including
    /// empty streams that produce no event positions to compare. No authority,
    /// native read or scanner-state change is performed by this cached check.
    pub(crate) fn validate_copy_context_scope(
        &self,
        scope: crate::runtime::transaction::persist::gc_control::ControlScope,
        stream: u32,
    ) -> Result<()> {
        ensure!(
            self.incarnation.high == scope.incarnation_high
                && self.incarnation.low == scope.incarnation_low
                && self.stream == stream,
            "copy context scanner scope or stream mismatch"
        );
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn safe_position(&self) -> Option<ReplayPosition> {
        self.safe_position
    }

    /// Inactive until control semantic validation can mint `start`. The index
    /// must enumerate this entire stream, in sequence order, under the same
    /// stable view as subsequent steps. Covered blocks may still be present;
    /// their entries are not read. Index ordinals are resolved here, not granted
    /// by an unchecked caller offset. This synchronous convenience drains the
    /// same builder used by cooperative callers.
    pub(crate) fn from_certified_start(
        view: &BlockRegionBackendView<'_>,
        region: u32,
        index: &dyn RecoveryLogIndex,
        start: &CertifiedStreamStart,
    ) -> Result<Self> {
        let mut builder = CertifiedReplayCursorBuilder::from_start(*start, region);
        while builder.step(view, index, usize::MAX)?.status == ScanStatus::More {}
        builder.finish()
    }

    /// Synchronous convenience over the same staged prefix validator.
    pub(crate) fn from_certified_prefix(
        view: &BlockRegionBackendView<'_>,
        region: u32,
        index: &dyn RecoveryLogIndex,
        start: &CertifiedPrefixStart,
    ) -> Result<Self> {
        let mut builder = CertifiedReplayCursorBuilder::from_prefix(start.clone(), region);
        while builder.step(view, index, usize::MAX)?.status == ScanStatus::More {}
        builder.finish()
    }

    /// Actual retained log descriptors from this unused authenticated start,
    /// including an empty required tail or retained-boundary block. This is
    /// metadata for dependency protection, never authority to retire a prefix.
    pub(crate) fn uncovered_log_blocks(
        &self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
    ) -> Result<Vec<IndexedLogBlock>> {
        ensure!(
            !self.poisoned
                && self.pending.is_none()
                && self.emitting.is_none()
                && self.read.previous_block.is_none(),
            "uncovered log inventory requires unused replay cursor"
        );
        let mut result = Vec::new();
        let mut ordinal = self.read.ordinal;
        while let Some(address) = index.block_at(view, ordinal)? {
            validate_certified_block(view, address, self.stream)?;
            result.push(address);
            ordinal = ordinal
                .checked_add(1)
                .context("uncovered log ordinal overflow")?;
        }
        Ok(result)
    }

    /// Consume a newly constructed, authenticated replay start and classify
    /// every uncovered transaction, including abandoned interior/tail entries.
    /// Uses exactly the strict metadata reader used by committed scanning. No
    /// final LP is fabricated, and covered/discharged prefixes are never read.
    pub(crate) fn classify_transactions(
        mut self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        emit: &mut dyn FnMut(ClassifiedTransaction) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            !self.poisoned
                && self.pending.is_none()
                && self.emitting.is_none()
                && self.read.previous_block.is_none()
                && !self.reject_abandoned,
            "raw transaction classification requires an unused replay cursor"
        );
        if let Some(start) = self.certified_start {
            start.validate_scope(view, start.closed().region)?;
        }
        if let Some(start) = &self.certified_prefix {
            start.validate_scope(view, start.scope().region)?;
        }
        let mut pending: Option<ClassifiedTransaction> = None;
        loop {
            let mut read = self.read;
            let result = self.read_one(view, index, &mut read)?;
            self.read = read;
            match result {
                ReadResult::Entry(entry, position) => {
                    if pending.as_ref().is_some_and(|p| p.txid != txid(entry)) {
                        emit(pending.take().unwrap())?;
                    }
                    let transaction = pending.get_or_insert_with(|| ClassifiedTransaction {
                        txid: txid(entry),
                        entries: Vec::new(),
                        final_lp: None,
                    });
                    transaction.entries.push((entry, position));
                    if is_final_lp(entry) {
                        transaction.final_lp = Some(position);
                        emit(pending.take().unwrap())?;
                        #[cfg(test)]
                        if entry.role()? != TxLogEntryRole::Gc {
                            crate::runtime::transaction::recovery_measurement::native(
                                |n, valid| {
                                    crate::runtime::transaction::recovery_measurement::increment(
                                        &mut n.classified_application_commit_visits,
                                        valid,
                                    )
                                },
                            );
                        }
                    }
                }
                ReadResult::BlockEnd => {}
                ReadResult::End => {
                    if let Some(transaction) = pending.take() {
                        emit(transaction)?;
                    }
                    return Ok(());
                }
            }
        }
    }

    pub(crate) fn step(
        &mut self,
        region: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        operation_budget: usize,
        emit: &mut dyn FnMut(CommittedScanEvent) -> Result<()>,
    ) -> Result<ScanProgress> {
        ensure!(
            !self.poisoned,
            "committed scan cursor invalidated by prior error"
        );
        ensure!(
            operation_budget > 0,
            "committed scan budget must be positive"
        );
        if let Some(start) = self.certified_start {
            // Region/index stability is the same contract as ordinary replay;
            // additionally refuse a different persistent incarnation per step.
            if let Err(error) = start.validate_scope(region, start.closed().region) {
                self.poisoned = true;
                return Err(error);
            }
        }
        if let Some(start) = &self.certified_prefix {
            if let Err(error) = start.validate_scope(region, start.scope().region) {
                self.poisoned = true;
                return Err(error);
            }
        }
        let result = self.step_inner(region, index, operation_budget, emit, None);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn step_inner(
        &mut self,
        region: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        budget: usize,
        emit: &mut dyn FnMut(CommittedScanEvent) -> Result<()>,
        mut bytes: Option<&mut u64>,
    ) -> Result<ScanProgress> {
        for operation in 0..budget {
            // Byte exhaustion cannot turn a large work allowance into a spin.
            // Begin/Commit need no read and may still use the remaining work.
            if bytes.as_deref().is_some_and(|remaining| *remaining == 0)
                && self
                    .emitting
                    .is_none_or(|output| output.began && output.read != output.end)
            {
                return Ok(ScanProgress {
                    operations: operation,
                    status: ScanStatus::More,
                });
            }
            if let Some(mut output) = self.emitting {
                if !output.began {
                    emit(CommittedScanEvent::Begin {
                        txid: output.txid,
                        start: self.pending.unwrap().position,
                    })?;
                    output.began = true;
                } else if output.read == output.end {
                    emit(CommittedScanEvent::Commit {
                        txid: output.txid,
                        after: output.after,
                    })?;
                    #[cfg(test)]
                    crate::runtime::transaction::recovery_measurement::native(|n, valid| {
                        crate::runtime::transaction::recovery_measurement::increment(
                            &mut n.cursor_commit_visits,
                            valid,
                        )
                    });
                    #[cfg(test)]
                    if output.application {
                        crate::runtime::transaction::recovery_measurement::native(|n, valid| {
                            crate::runtime::transaction::recovery_measurement::increment(
                                &mut n.cursor_application_commit_visits,
                                valid,
                            )
                        });
                    }
                    self.safe_position = Some(output.after);
                    self.pending = None;
                    self.emitting = None;
                    continue;
                } else {
                    let Some(result) =
                        self.read_next(region, index, &mut output.read, bytes.as_deref_mut())?
                    else {
                        self.emitting = Some(output);
                        continue;
                    };
                    match result {
                        ReadResult::Entry(entry, position) => {
                            ensure!(
                                txid(entry) == output.txid,
                                "transaction changed during committed scan emission"
                            );
                            emit(CommittedScanEvent::Entry {
                                entry,
                                position,
                                publication: CommittedPublicationIdentity {
                                    txid: output.txid,
                                    final_lp: output.final_lp,
                                    ordinal: output.ordinal,
                                },
                            })?;
                            #[cfg(test)]
                            if entry.role()? == TxLogEntryRole::TObjectPub {
                                crate::runtime::transaction::recovery_measurement::native(
                                    |n, valid| {
                                        crate::runtime::transaction::recovery_measurement::increment(
                                            &mut n.cursor_publication_visits,
                                            valid,
                                        )
                                    },
                                );
                            }
                            output.ordinal = output
                                .ordinal
                                .checked_add(1)
                                .context("committed publication ordinal overflow")?;
                        }
                        ReadResult::BlockEnd => {}
                        ReadResult::End => bail!("committed transaction disappeared during replay"),
                    }
                }
                self.emitting = Some(output);
                continue;
            }
            let start = self.read;
            let mut read = self.read;
            let Some(result) = self.read_next(region, index, &mut read, bytes.as_deref_mut())?
            else {
                continue;
            };
            self.read = read;
            match result {
                ReadResult::Entry(entry, position) => {
                    self.read = read;
                    ensure!(
                        !self.reject_abandoned
                            || self
                                .pending
                                .is_none_or(|pending| pending.txid == txid(entry)),
                        "capture contains an abandoned transaction without rollback discharge"
                    );
                    if self
                        .pending
                        .is_none_or(|pending| pending.txid != txid(entry))
                    {
                        self.pending = Some(Pending {
                            start: ReadCursor {
                                previous_sequence: Some(position.sequence),
                                previous_block: Some(position.block),
                                ..start
                            },
                            position,
                            txid: txid(entry),
                        });
                    }
                    if is_final_lp(entry) {
                        self.emitting = Some(Emitting {
                            read: self.pending.unwrap().start,
                            end: read,
                            after: ReplayPosition {
                                entry: position.entry + 1,
                                ..position
                            },
                            txid: txid(entry),
                            began: false,
                            final_lp: position,
                            ordinal: 0,
                            #[cfg(test)]
                            application: entry.role()? != TxLogEntryRole::Gc,
                        });
                    }
                }
                ReadResult::BlockEnd => self.read = read,
                ReadResult::End => {
                    // Revisit the unresolved LP on the next call; do not let a
                    // late commit below an append frontier become invisible.
                    let status = if let Some(pending) = self.pending {
                        self.read = pending.start;
                        ScanStatus::AwaitingCommit
                    } else {
                        ScanStatus::Exhausted
                    };
                    return Ok(ScanProgress {
                        operations: operation + 1,
                        status,
                    });
                }
            }
        }
        Ok(ScanProgress {
            operations: budget,
            status: ScanStatus::More,
        })
    }

    fn read_next(
        &mut self,
        region: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        read: &mut ReadCursor,
        bytes: Option<&mut u64>,
    ) -> Result<Option<ReadResult>> {
        if let Some(bytes) = bytes {
            self.read_staged(region, index, read, bytes)
        } else {
            ensure!(
                self.ranged_read.is_none(),
                "cannot switch replay mode during a staged read"
            );
            self.read_one(region, index, read).map(Some)
        }
    }

    fn validate_read_metadata(
        &mut self,
        block_size: usize,
        address: IndexedLogBlock,
        meta: super::super::durable_log::BlockMeta,
        header: LogBlockHeader,
        read: &mut ReadCursor,
    ) -> Result<ReplayPosition> {
        if self.certified_start.is_some()
            || self.certified_prefix.is_some()
            || self.reject_abandoned
        {
            validate_certified_block_parts(block_size, address, self.stream, meta, header)?;
        }
        ensure!(
            meta.is_active_or_sealed()?
                && meta.kind()? == BlockKind::Log
                && meta.generation == address.generation,
            "replay log block generation or kind mismatch"
        );
        ensure!(
            header.magic == LOG_BLOCK_MAGIC
                && header.stream_id == self.stream
                && header.block_seq == address.sequence,
            "replay log index identity mismatch"
        );
        ensure!(
            header.entry_count as usize
                <= (block_size - size_of::<LogBlockHeader>()) / size_of::<TxLogEntry>(),
            "replay log entry count exceeds capacity"
        );
        let position = ReplayPosition {
            incarnation: self.incarnation,
            stream: self.stream,
            block: address.block,
            generation: address.generation,
            sequence: address.sequence,
            entry: read.entry,
        };
        if let Some(start) = self.initial_certified_start {
            validate_certified_first(start, address, read.entry)?;
            self.initial_certified_start = None;
            self.initial_boundary = Some(position);
        }
        if let Some(boundary) = self.initial_boundary {
            ensure!(
                position == boundary,
                "replay boundary log address or generation mismatch"
            );
            self.initial_boundary = None;
        } else if read.previous_sequence.is_none() {
            // Nonzero starts are legal only with an explicitly supplied anchor.
            ensure!(
                address.sequence == 0,
                "retired replay prefix requires a durable boundary"
            );
        }
        if let Some(previous) = read.previous_sequence {
            ensure!(
                (read.previous_block == Some(address.block) && address.sequence == previous)
                    || (read.previous_block != Some(address.block)
                        && previous.checked_add(1) == Some(address.sequence)),
                "replay refuses to group transactions across a retired log gap"
            );
        }
        read.previous_sequence = Some(address.sequence);
        read.previous_block = Some(address.block);
        ensure!(
            read.entry <= header.entry_count,
            "replay boundary exceeds log tail"
        );
        Ok(position)
    }

    fn validate_read_entry(bytes: &[u8], position: ReplayPosition) -> Result<TxLogEntry> {
        #[cfg(not(test))]
        let _ = position;
        let entry = TxLogEntry::from_bytes(bytes)?;
        #[cfg(test)]
        crate::runtime::transaction::recovery_measurement::entry(
            (
                [position.incarnation.high, position.incarnation.low],
                position.stream,
                position.block,
                position.generation,
                position.entry,
            ),
            true,
            entry.validate_crc32(),
        );
        ensure!(entry.validate_crc32(), "corrupt committed scan log entry");
        entry.role()?;
        Ok(entry)
    }

    fn read_one(
        &mut self,
        region: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        read: &mut ReadCursor,
    ) -> Result<ReadResult> {
        let Some(address) = index.block_at(region, read.ordinal)? else {
            ensure!(
                self.certified_start.is_none() || read.previous_sequence.is_none(),
                "certified replay tail disappeared from its index"
            );
            if let Some(start) = self.initial_certified_start {
                ensure!(
                    matches!(start.resume(), CertifiedResume::EmptyFrontier { .. }),
                    "certified replay required tail is missing"
                );
            }
            return Ok(ReadResult::End);
        };
        let meta = region.block_meta(address.block)?;
        let header = region.log_block_header(address.block)?;
        let position =
            self.validate_read_metadata(region.block_size(), address, meta, header, read)?;
        if read.entry == header.entry_count {
            // Keep an active tail address so a later append or LP change can be
            // observed. Move only if the index actually supplies a successor.
            if index.block_at(region, read.ordinal + 1)?.is_none() {
                return Ok(ReadResult::End);
            }
            read.ordinal += 1;
            read.entry = 0;
            return Ok(ReadResult::BlockEnd);
        }
        let offset = (address.block as usize)
            .checked_mul(region.block_size())
            .and_then(|base| base.checked_add(size_of::<LogBlockHeader>()))
            .and_then(|base| base.checked_add(read.entry as usize * size_of::<TxLogEntry>()))
            .context("replay entry byte offset overflow")?;
        let bytes = region.read(offset, 32)?;
        let entry = Self::validate_read_entry(&bytes, position)?;
        read.entry += 1;
        Ok(ReadResult::Entry(entry, position))
    }
}

fn validate_certified_block(
    view: &BlockRegionBackendView<'_>,
    address: IndexedLogBlock,
    stream: u32,
) -> Result<()> {
    let meta = view.block_meta(address.block)?;
    let header = view.log_block_header(address.block)?;
    validate_certified_block_parts(view.block_size(), address, stream, meta, header)
}

fn validate_certified_block_parts(
    block_size: usize,
    address: IndexedLogBlock,
    stream: u32,
    meta: super::super::durable_log::BlockMeta,
    header: LogBlockHeader,
) -> Result<()> {
    // Fresh allocations have generation zero; only exact equality establishes
    // identity, together with active allocation state, kind, scope and geometry.
    ensure!(
        meta.is_active_or_sealed()?
            && meta.kind()? == BlockKind::Log
            && meta.generation == address.generation
            && meta.chunk_start == address.block
            && meta.chunk_blocks == 1
            && meta.owner_thread == stream
            && header.magic == LOG_BLOCK_MAGIC
            && header.stream_id == stream
            && header.block_seq == address.sequence,
        "certified replay log identity or generation mismatch"
    );
    let capacity = block_size
        .checked_sub(size_of::<LogBlockHeader>())
        .context("certified replay block is smaller than its log header")?
        / size_of::<TxLogEntry>();
    ensure!(
        header.entry_count as usize <= capacity,
        "certified replay log count exceeds capacity"
    );
    Ok(())
}

fn validate_certified_first(
    start: CertifiedStreamStart,
    address: IndexedLogBlock,
    entry: u32,
) -> Result<()> {
    let cut = start.closed();
    let actual = ReplayPosition {
        incarnation: cut.replay_position().incarnation,
        stream: cut.stream,
        block: address.block,
        generation: address.generation,
        sequence: address.sequence,
        entry,
    };
    match start.resume() {
        CertifiedResume::RetainedBoundary => ensure!(
            actual == cut.replay_position(),
            "certified retained boundary identity mismatch"
        ),
        CertifiedResume::RequiredTail(expected) => ensure!(
            actual == expected,
            "certified required successor identity mismatch"
        ),
        CertifiedResume::EmptyFrontier {
            next_log_sequence, ..
        } => ensure!(
            actual.sequence == next_log_sequence && actual.entry == 0,
            "certified empty frontier has an unexpected first tail"
        ),
    }
    Ok(())
}

#[cfg(test)]
mod certified_tests;
