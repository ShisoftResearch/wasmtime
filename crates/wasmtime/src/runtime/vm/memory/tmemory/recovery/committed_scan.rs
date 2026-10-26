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
use super::*;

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
    poisoned: bool,
}

enum ReadResult {
    Entry(TxLogEntry, ReplayPosition),
    BlockEnd,
    End,
}

impl CommittedStreamCursor {
    pub(crate) fn new(incarnation: StorageIncarnation, stream: u32) -> Self {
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
            poisoned: false,
        }
    }

    /// `boundary` must be a closed transaction position certified by a durable
    /// manifest, or a previously returned `safe_position`. Never pass a raw
    /// append offset here. The caller validates the storage incarnation against
    /// the backend before constructing the cursor. Ordinals refer to this index.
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

    pub(crate) fn safe_position(&self) -> Option<ReplayPosition> {
        self.safe_position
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
        let result = self.step_inner(region, index, operation_budget, emit);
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
    ) -> Result<ScanProgress> {
        for operation in 0..budget {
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
                    self.safe_position = Some(output.after);
                    self.pending = None;
                    self.emitting = None;
                    continue;
                } else {
                    match self.read_one(region, index, &mut output.read)? {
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
            let result = self.read_one(region, index, &mut read)?;
            self.read = read;
            match result {
                ReadResult::Entry(entry, position) => {
                    self.read = read;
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

    fn read_one(
        &mut self,
        region: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        read: &mut ReadCursor,
    ) -> Result<ReadResult> {
        let Some(address) = index.block_at(region, read.ordinal)? else {
            return Ok(ReadResult::End);
        };
        let meta = region.block_meta(address.block)?;
        ensure!(
            meta.is_active_or_sealed()?
                && meta.kind()? == BlockKind::Log
                && meta.generation == address.generation,
            "replay log block generation or kind mismatch"
        );
        let header = region.log_block_header(address.block)?;
        ensure!(
            header.magic == LOG_BLOCK_MAGIC
                && header.stream_id == self.stream
                && header.block_seq == address.sequence,
            "replay log index identity mismatch"
        );
        ensure!(
            header.entry_count as usize
                <= (region.block_size() - size_of::<LogBlockHeader>()) / size_of::<TxLogEntry>(),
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
        let u32_at = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let entry = TxLogEntry {
            logical_id: u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            version: u32_at(8),
            tx_meta: u32_at(12),
            data_block: u32_at(16),
            data_offset: u32_at(20),
            crc32: u32_at(24),
            entry_meta: u32_at(28),
        };
        ensure!(entry.validate_crc32(), "corrupt committed scan log entry");
        entry.role()?;
        read.entry += 1;
        Ok(ReadResult::Entry(entry, position))
    }
}
