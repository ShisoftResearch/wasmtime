//! Bounded raw transaction classification. Abandoned and unresolved entries
//! are reread individually; no transaction-sized vector is retained or copied.
use super::*;
use crate::runtime::transaction::durable_gc::ReadBudget;

#[derive(Clone, Copy, Debug)]
pub(crate) struct RawClassifiedEntry {
    pub(crate) entry: TxLogEntry,
    pub(crate) position: ReplayPosition,
    pub(crate) committed: bool,
}
/// One actual classified group. Adjacent final LPs with the same txid still
/// produce separate boundaries. This is raw observation, not replay authority.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RawTransactionBoundary {
    pub(crate) txid: u32,
    pub(crate) final_lp: Option<ReplayPosition>,
}
#[derive(Clone, Copy, Debug)]
struct Output {
    read: ReadCursor,
    end: ReadCursor,
    txid: u32,
    final_lp: Option<ReplayPosition>,
}
#[derive(Clone, Copy, Debug)]
struct Deferred {
    entry: TxLogEntry,
    position: ReplayPosition,
    before: ReadCursor,
    after: ReadCursor,
}
#[derive(Debug)]
pub(crate) struct RawTransactionCursor {
    scan: CommittedStreamCursor,
    pending: Option<Pending>,
    output: Option<Output>,
    deferred: Option<Deferred>,
    terminal: bool,
    done: bool,
    poisoned: bool,
}
impl CommittedStreamCursor {
    pub(crate) fn into_raw_classifier(self) -> Result<RawTransactionCursor> {
        ensure!(
            !self.poisoned
                && self.pending.is_none()
                && self.emitting.is_none()
                && self.read.previous_block.is_none()
                && self.ranged_read.is_none()
                && !self.reject_abandoned,
            "raw classification requires an unused replay cursor"
        );
        Ok(RawTransactionCursor {
            scan: self,
            pending: None,
            output: None,
            deferred: None,
            terminal: false,
            done: false,
            poisoned: false,
        })
    }
}
impl RawTransactionCursor {
    pub(crate) fn step_ranged(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        budget: ReadBudget,
        emit: &mut dyn FnMut(RawClassifiedEntry) -> Result<()>,
    ) -> Result<RangedScanProgress> {
        self.step_ranged_with_boundary(view, index, budget, emit, &mut |_| Ok(()))
    }
    /// The boundary callback runs once, after every entry was emitted, before
    /// clearing the classified group, and costs one work unit (zero bytes).
    /// A callback error poisons the cursor, including a failed boundary callback.
    pub(crate) fn step_ranged_with_boundary(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        budget: ReadBudget,
        emit: &mut dyn FnMut(RawClassifiedEntry) -> Result<()>,
        boundary: &mut dyn FnMut(RawTransactionBoundary) -> Result<()>,
    ) -> Result<RangedScanProgress> {
        let result = self.advance(view, index, budget, emit, boundary);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn advance(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        budget: ReadBudget,
        emit: &mut dyn FnMut(RawClassifiedEntry) -> Result<()>,
        boundary: &mut dyn FnMut(RawTransactionBoundary) -> Result<()>,
    ) -> Result<RangedScanProgress> {
        ensure!(
            !self.poisoned,
            "raw classification requires restart after error"
        );
        ensure!(
            budget.work > 0 && budget.bytes > 0,
            "raw classification budget must be positive"
        );
        let mut bytes = budget.bytes;
        let mut operations = 0;
        let work = usize::try_from(budget.work).unwrap_or(usize::MAX);
        while !self.done && operations < work {
            if let Some(mut output) = self.output {
                if output.read == output.end {
                    boundary(RawTransactionBoundary {
                        txid: output.txid,
                        final_lp: output.final_lp,
                    })?;
                    self.output = None;
                    self.pending = None;
                    operations += 1;
                    continue;
                }
                if bytes == 0 {
                    break;
                }
                let result = self
                    .scan
                    .read_staged(view, index, &mut output.read, &mut bytes)?;
                operations += 1;
                match result {
                    Some(ReadResult::Entry(entry, position)) => {
                        ensure!(
                            txid(entry) == output.txid,
                            "transaction changed during raw classification"
                        );
                        emit(RawClassifiedEntry {
                            entry,
                            position,
                            committed: output.final_lp.is_some(),
                        })?;
                    }
                    Some(ReadResult::BlockEnd) | None => {}
                    Some(ReadResult::End) => ensure!(
                        output.read == output.end,
                        "raw transaction disappeared during classification"
                    ),
                }
                self.output = Some(output);
                continue;
            }
            if let Some(deferred) = self.deferred.take() {
                self.observe(deferred)?;
                operations += 1;
                continue;
            }
            if self.terminal {
                self.done = true;
                operations += 1;
                continue;
            }
            if bytes == 0 {
                break;
            }
            let before = self.scan.read;
            let mut after = before;
            let result = self.scan.read_staged(view, index, &mut after, &mut bytes)?;
            operations += 1;
            if let Some(result) = result {
                self.scan.read = after;
                match result {
                    ReadResult::Entry(entry, position) => {
                        let deferred = Deferred {
                            entry,
                            position,
                            before,
                            after,
                        };
                        if let Some(pending) = self.pending {
                            if pending.txid != txid(entry) {
                                self.output = Some(Output {
                                    read: pending.start,
                                    end: before,
                                    txid: pending.txid,
                                    final_lp: None,
                                });
                                self.deferred = Some(deferred);
                                continue;
                            }
                        }
                        self.observe(deferred)?;
                    }
                    ReadResult::BlockEnd => {}
                    ReadResult::End => {
                        self.terminal = true;
                        if let Some(pending) = self.pending {
                            self.output = Some(Output {
                                read: pending.start,
                                end: after,
                                txid: pending.txid,
                                final_lp: None,
                            });
                        }
                    }
                }
            }
        }
        Ok(RangedScanProgress {
            bytes: budget.bytes - bytes,
            operations,
            status: if self.done {
                ScanStatus::Exhausted
            } else {
                ScanStatus::More
            },
        })
    }
    fn observe(&mut self, deferred: Deferred) -> Result<()> {
        let Deferred {
            entry,
            position,
            before,
            after,
        } = deferred;
        let pending = *self.pending.get_or_insert(Pending {
            start: ReadCursor {
                previous_sequence: Some(position.sequence),
                previous_block: Some(position.block),
                ..before
            },
            position,
            txid: txid(entry),
        });
        ensure!(
            pending.txid == txid(entry),
            "raw transaction classification state changed"
        );
        if is_final_lp(entry) {
            self.output = Some(Output {
                read: pending.start,
                end: after,
                txid: pending.txid,
                final_lp: Some(position),
            });
        }
        Ok(())
    }
}

/// Physical fixed-entry observations for exclusive snapshot streams. This is
/// deliberately not a CommittedScanEvent or ordinary publication witness: the
/// consumer must validate that stream's independent final-LP protocol itself.
#[derive(Debug)]
pub(crate) struct PhysicalLogEntryCursor {
    scan: CommittedStreamCursor,
    address: IndexedLogBlock,
    done: bool,
    poisoned: bool,
}
struct OneBlock(IndexedLogBlock);
impl RecoveryLogIndex for OneBlock {
    fn block_at(
        &self,
        _: &BlockRegionBackendView<'_>,
        ordinal: usize,
    ) -> Result<Option<IndexedLogBlock>> {
        self.resident_block_at(ordinal)
    }
    fn resident_block_at(&self, ordinal: usize) -> Result<Option<IndexedLogBlock>> {
        Ok((ordinal == 0).then_some(self.0))
    }
}
impl PhysicalLogEntryCursor {
    pub(crate) fn new(
        incarnation: StorageIncarnation,
        stream: u32,
        address: IndexedLogBlock,
    ) -> Self {
        let mut scan = CommittedStreamCursor::new(incarnation, stream);
        // An actual physical descriptor anchors this RAW reader only. No
        // closed-boundary or ordinary-publication authority escapes this type.
        scan.initial_boundary = Some(ReplayPosition {
            incarnation,
            stream,
            block: address.block,
            generation: address.generation,
            sequence: address.sequence,
            entry: 0,
        });
        Self {
            scan,
            address,
            done: false,
            poisoned: false,
        }
    }
    pub(crate) fn step_ranged(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        budget: ReadBudget,
        emit: &mut dyn FnMut(TxLogEntry, ReplayPosition) -> Result<()>,
    ) -> Result<RangedScanProgress> {
        let result = (|| {
            ensure!(!self.poisoned, "physical log observation requires restart");
            ensure!(
                budget.bytes > 0 && budget.work > 0,
                "physical log budget must be positive"
            );
            let mut bytes = budget.bytes;
            let mut operations = 0;
            while !self.done && bytes > 0 && (operations as u64) < budget.work {
                let mut read = self.scan.read;
                let result =
                    self.scan
                        .read_staged(view, &OneBlock(self.address), &mut read, &mut bytes)?;
                operations += 1;
                if let Some(result) = result {
                    self.scan.read = read;
                    match result {
                        ReadResult::Entry(entry, position) => emit(entry, position)?,
                        ReadResult::End => self.done = true,
                        ReadResult::BlockEnd => bail!("single physical log unexpectedly advanced"),
                    }
                }
            }
            Ok(RangedScanProgress {
                bytes: budget.bytes - bytes,
                operations,
                status: if self.done {
                    ScanStatus::Exhausted
                } else {
                    ScanStatus::More
                },
            })
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
}

#[cfg(test)]
mod tests;
