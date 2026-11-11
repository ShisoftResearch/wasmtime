//! Per-stream, read-only GC copy provenance. The enclosing builder owns all
//! provisional outputs and the live native observation until complete finish.
use super::super::certificates::CertificateRecordCursor;
use super::super::committed_scan::RecoveryLogIndex;
use super::*;
use crate::runtime::transaction::GC_RELOCATION_STREAM;
use crate::runtime::transaction::persist::{GcCopyCertificate, gc_control::ControlScope};
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};
use alloc::vec::IntoIter;

/// Only the existing ordinary-domain filters differ. This is not a selected
/// replay capability: the caller supplies the actual prepared scanner separately.
#[derive(Clone, Copy, Debug)]
pub(crate) enum CopyContextStreamMode {
    Genesis,
    Selected,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CopyContextStreamEvent {
    Ordinary(OrdinaryCopyOrigin),
    Certificate(GcCopyCertificate),
}
#[derive(Debug)]
pub(crate) struct CopyContextStreamCursor {
    scope: ControlScope,
    stream: u32,
    mode: CopyContextStreamMode,
    scan: Option<CommittedStreamCursor>,
    transaction: Option<u32>,
    record: Option<CertificateRecordCursor>,
    authenticated: Option<IntoIter<GcCopyCertificate>>,
    expected_commit: Option<ReplayPosition>,
    emitting: Option<IntoIter<GcCopyCertificate>>,
    previous_certificate: Option<(u64, u64)>,
    done: bool,
    poisoned: bool,
}
impl CopyContextStreamCursor {
    /// O(1), no reads or collection construction. Prefix eligibility belongs to
    /// the supplied actual selected preparation or untrimmed genesis scanner.
    pub(crate) fn new(
        scope: ControlScope,
        stream: u32,
        scan: CommittedStreamCursor,
        mode: CopyContextStreamMode,
    ) -> Result<Self> {
        scan.validate_copy_context_scope(scope, stream)?;
        ensure!(
            super::super::closed_cuts::is_application_log_stream(stream)
                || stream == GC_RELOCATION_STREAM,
            "copy context stream is not ordinary or relocation"
        );
        Ok(Self {
            scope,
            stream,
            mode,
            scan: Some(scan),
            transaction: None,
            record: None,
            authenticated: None,
            expected_commit: None,
            emitting: None,
            previous_certificate: None,
            done: false,
            poisoned: false,
        })
    }
    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        budget: ReadBudget,
        emit: &mut dyn FnMut(CopyContextStreamEvent) -> Result<()>,
    ) -> Result<SourcePreparation> {
        let result = self.advance(view, index, budget, emit);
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
        emit: &mut dyn FnMut(CopyContextStreamEvent) -> Result<()>,
    ) -> Result<SourcePreparation> {
        ensure!(
            !self.poisoned,
            "copy context stream requires restart after error"
        );
        let mut p = SourcePreparation::default();
        if self.done {
            p.done = true;
            return Ok(p);
        }
        if budget.work == 0 {
            return Ok(p);
        }
        ensure!(
            budget.bytes > 0,
            "copy context stream needs a positive byte budget"
        );
        while p.work < budget.work && !self.done {
            if let Some(group) = &mut self.emitting {
                if let Some(certificate) = group.next() {
                    emit(CopyContextStreamEvent::Certificate(certificate))?;
                    self.previous_certificate = Some((certificate.serial, certificate.epoch));
                } else {
                    self.emitting = None;
                }
                p.work += 1;
                continue;
            }
            if p.bytes == budget.bytes {
                break;
            }
            if let Some(record) = &mut self.record {
                let q = record.step(
                    view,
                    ReadBudget {
                        bytes: budget.bytes - p.bytes,
                        work: budget.work - p.work,
                    },
                )?;
                p.bytes += q.bytes;
                p.work += q.work;
                if q.done {
                    // Complete body CRC gates the whole group. Transfer its
                    // allocation, then wait for the actual stream Commit.
                    self.authenticated = Some(self.record.take().unwrap().finish()?.into_iter());
                } else if q.work == 0 {
                    break;
                }
                continue;
            }
            let mut scan = self.scan.take().context("copy context scanner missing")?;
            // At most one event is dispatched, so body authentication can run
            // between Entry and Commit and no callback hides an output loop.
            let result = scan.step_ranged(
                view,
                index,
                ReadBudget {
                    bytes: budget.bytes - p.bytes,
                    work: 1,
                },
                &mut |event| self.observe(event, emit),
            );
            self.scan = Some(scan);
            let q = result?;
            p.bytes += q.bytes;
            p.work += u64::try_from(q.operations)?;
            match q.status {
                ScanStatus::More => {}
                ScanStatus::AwaitingCommit | ScanStatus::Exhausted => {
                    ensure!(
                        self.transaction.is_none()
                            && self.record.is_none()
                            && self.authenticated.is_none()
                            && self.expected_commit.is_none()
                            && self.emitting.is_none(),
                        "copy context certificate scan ended before commit"
                    );
                    self.done = true;
                }
            }
            if q.operations == 0 && !self.done {
                break;
            }
        }
        p.done = self.done;
        Ok(p)
    }
    fn validate_position(&self, p: ReplayPosition) -> Result<()> {
        ensure!(
            p.incarnation.high == self.scope.incarnation_high
                && p.incarnation.low == self.scope.incarnation_low
                && p.stream == self.stream,
            "copy context publication storage scope mismatch"
        );
        Ok(())
    }
    fn observe(
        &mut self,
        event: CommittedScanEvent,
        emit: &mut dyn FnMut(CopyContextStreamEvent) -> Result<()>,
    ) -> Result<()> {
        match event {
            CommittedScanEvent::Begin { txid, start } => {
                self.validate_position(start)?;
                ensure!(
                    self.transaction.replace(txid).is_none(),
                    "unfinished copy context transaction"
                );
            }
            CommittedScanEvent::Entry {
                entry,
                position,
                publication,
            } => {
                self.validate_position(position)?;
                self.validate_position(publication.final_lp)?;
                ensure!(
                    self.transaction == Some(publication.txid),
                    "copy context transaction identity changed"
                );
                if self.stream == GC_RELOCATION_STREAM {
                    ensure!(
                        self.record.is_none()
                            && self.authenticated.is_none()
                            && self.expected_commit.is_none(),
                        "certificate transaction must be a singleton GC final LP"
                    );
                    self.record = Some(CertificateRecordCursor::new(self.scope, event)?);
                    self.expected_commit = Some(ReplayPosition {
                        entry: publication
                            .final_lp
                            .entry
                            .checked_add(1)
                            .context("certificate closing entry overflow")?,
                        ..publication.final_lp
                    });
                } else if entry.role()? == TxLogEntryRole::TObjectPub {
                    let object = match self.mode {
                        CopyContextStreamMode::Genesis => {
                            if matches!(
                                packed_granule_domain(entry.logical_id),
                                Ok(PackedGranuleDomain::TStruct | PackedGranuleDomain::TArray)
                            ) {
                                Some(unpack_object_granule_id(entry.logical_id)?.1)
                            } else {
                                None
                            }
                        }
                        CopyContextStreamMode::Selected => {
                            unpack_object_granule_id(entry.logical_id)
                                .ok()
                                .map(|(_, id)| id)
                        }
                    };
                    if object.is_some() {
                        emit(CopyContextStreamEvent::Ordinary(OrdinaryCopyOrigin {
                            region: self.scope.region,
                            publication,
                            position,
                            entry,
                        }))?;
                    }
                }
            }
            CommittedScanEvent::Commit { txid, after } => {
                self.validate_position(after)?;
                ensure!(
                    self.transaction.take() == Some(txid),
                    "copy context commit identity changed"
                );
                if self.stream == GC_RELOCATION_STREAM {
                    ensure!(
                        self.expected_commit.take() == Some(after) && self.record.is_none(),
                        "certificate commit position changed"
                    );
                    let group = self
                        .authenticated
                        .take()
                        .context("committed certificate transaction is empty")?;
                    let first = group
                        .as_slice()
                        .first()
                        .context("committed certificate group is empty")?;
                    if let Some((serial, epoch)) = self.previous_certificate {
                        ensure!(
                            first.serial >= serial && first.epoch >= epoch,
                            "certificates are not in monotonic commit order"
                        );
                    }
                    self.emitting = Some(group);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
