//! Private committed metadata for one retained F stream. The existing shared
//! event reader owns transaction eligibility; no body parser or LP buffering
//! is duplicated here. The caller keeps admission/source stamps current.
use super::super::certificates::{CertificateRecordCursor, GcRecordValidationCursor};
use super::super::committed_scan::{CommittedStreamCursor, RecoveryLogIndex};
use super::*;
use crate::runtime::transaction::SourcePreparation;
use crate::runtime::transaction::durable_gc::ReadBudget;
use crate::runtime::transaction::persist::GcCopyCertificate;

/// Old no-C replay inspects this reserved stream although application birth
/// allocation and retained cuts exclude it. Do not drop its validation gates.
#[cfg(test)]
pub(super) const GENESIS_RESERVED_STREAM: u32 = 0x1fff_fffe;

/// Exact ordinary replay skip list from recovery::replay_stream. In
/// particular GC_COPY_STREAM and 0x1fff_fffe are not skipped by that path.
pub(super) fn genesis_replayed_stream(stream: u32) -> bool {
    !matches!(
        stream,
        crate::runtime::transaction::PAGED_GC_STREAM
            | crate::runtime::transaction::GC_RELOCATION_STREAM
            | closed_cuts::REMOVED_DIRECTORY_STREAM
            | control::GC_CONTROL_STREAM
            | control::GC_CARRIER_STREAM
    )
}

#[derive(Debug)]
pub(crate) struct RetainedStreamMetadata {
    /// ALL TObjectPub events, including roots, sizes and unknown packed
    /// domains. The global nonobject/resident gate must receive every one.
    pub(crate) publications: BTreeMap<u64, CommittedScanEvent>,
    pub(crate) committed_undo: BTreeMap<u64, CommittedScanEvent>,
    pub(crate) gc_identities: BTreeSet<(u64, u64)>,
    pub(crate) ordinary: BTreeMap<(u64, u32), copy_origins::OrdinaryCopyOrigin>,
    /// Physical commit order, not certificate serial sorting. The canonical
    /// join orders global scoped serials only after every stream completes.
    pub(crate) certificates: BTreeMap<u64, GcCopyCertificate>,
    pub(crate) application_commits: u64,
    pub(crate) last: Option<ClosedLogPosition>,
}

#[derive(Debug)]
pub(crate) struct RetainedStreamCursor {
    scope: ControlScope,
    stream: u32,
    scan: CommittedStreamCursor,
    record: Option<CertificateRecordCursor>,
    gc_record: Option<GcRecordValidationCursor>,
    pending_group: Option<Vec<GcCopyCertificate>>,
    committed_group: Option<alloc::vec::IntoIter<GcCopyCertificate>>,
    previous_certificate: Option<GcCopyCertificate>,
    ordinal: u64,
    application: bool,
    result: RetainedStreamMetadata,
    done: bool,
    poisoned: bool,
}

impl RetainedStreamCursor {
    /// The scan is either genesis or the selected authority's completed staged
    /// builder. A raw caller-provided cut never supplies replay permission.
    pub(crate) fn new(
        scope: ControlScope,
        stream: u32,
        scan: CommittedStreamCursor,
        baseline_application_commits: u64,
    ) -> Result<Self> {
        ensure!(
            genesis_replayed_stream(stream)
                || stream == crate::runtime::transaction::GC_RELOCATION_STREAM,
            "retained metadata scanner names an unrelated maintenance stream"
        );
        Ok(Self {
            scope,
            stream,
            scan,
            record: None,
            gc_record: None,
            pending_group: None,
            committed_group: None,
            previous_certificate: None,
            ordinal: 0,
            application: false,
            result: RetainedStreamMetadata {
                publications: BTreeMap::new(),
                committed_undo: BTreeMap::new(),
                gc_identities: BTreeSet::new(),
                ordinary: BTreeMap::new(),
                certificates: BTreeMap::new(),
                application_commits: baseline_application_commits,
                last: None,
            },
            done: false,
            poisoned: false,
        })
    }

    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        ensure!(
            !self.poisoned,
            "retained stream requires restart after error"
        );
        let result = self.advance(view, index, budget);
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
    ) -> Result<SourcePreparation> {
        let mut progress = SourcePreparation::default();
        ensure!(
            self.done || budget.work == 0 || budget.bytes > 0,
            "retained stream needs a positive byte budget"
        );
        while progress.work < budget.work && !self.done {
            let remaining = ReadBudget {
                bytes: budget.bytes - progress.bytes,
                work: budget.work - progress.work,
            };
            if let Some(group) = &mut self.committed_group {
                if let Some(certificate) = group.next() {
                    let ordinal = self.ordinal;
                    self.ordinal = ordinal
                        .checked_add(1)
                        .context("certificate observation count overflow")?;
                    self.result.certificates.insert(ordinal, certificate);
                } else {
                    self.committed_group = None;
                }
                progress.work += 1;
                continue;
            }
            if let Some(record) = &mut self.record {
                if remaining.bytes == 0 {
                    break;
                }
                let p = record.step(view, remaining)?;
                progress.bytes += p.bytes;
                progress.work += p.work;
                ensure!(p.work > 0 || p.done, "certificate reader made no progress");
                if p.done {
                    self.pending_group = Some(self.record.take().unwrap().finish()?);
                }
                continue;
            }
            if let Some(record) = &mut self.gc_record {
                if remaining.bytes == 0 {
                    break;
                }
                let p = record.step(view, remaining)?;
                progress.bytes += p.bytes;
                progress.work += p.work;
                ensure!(p.work > 0 || p.done, "GC record reader made no progress");
                if p.done {
                    let identity = self.gc_record.take().unwrap().finish()?;
                    ensure!(
                        self.result.gc_identities.insert(identity),
                        "duplicate committed GC record"
                    );
                }
                continue;
            }
            if remaining.bytes == 0 {
                break;
            }
            let mut event = None;
            let p = self.scan.step_ranged(
                view,
                index,
                ReadBudget {
                    bytes: remaining.bytes,
                    work: 1,
                },
                &mut |e| {
                    ensure!(
                        event.is_none(),
                        "multiple events in one retained metadata unit"
                    );
                    event = Some(e);
                    Ok(())
                },
            )?;
            progress.bytes += p.bytes;
            progress.work += u64::try_from(p.operations)?;
            if let Some(event) = event {
                ensure!(p.operations > 0, "unaccounted retained metadata event");
                self.event(event)?;
            }
            match p.status {
                ScanStatus::More => ensure!(
                    p.operations > 0 || p.bytes > 0,
                    "retained event scan made no progress"
                ),
                ScanStatus::AwaitingCommit | ScanStatus::Exhausted => {
                    ensure!(
                        self.pending_group.is_none()
                            && self.record.is_none()
                            && self.gc_record.is_none()
                            && self.committed_group.is_none(),
                        "certificate scan ended before commit"
                    );
                    self.done = true;
                }
            }
        }
        progress.done = self.done;
        Ok(progress)
    }

    fn event(&mut self, event: CommittedScanEvent) -> Result<()> {
        if self.stream == crate::runtime::transaction::GC_RELOCATION_STREAM {
            match event {
                CommittedScanEvent::Begin { .. } => ensure!(
                    self.pending_group.is_none(),
                    "unfinished certificate transaction"
                ),
                CommittedScanEvent::Entry { .. } => {
                    ensure!(
                        self.pending_group.is_none(),
                        "certificate transaction is not singleton"
                    );
                    self.record = Some(CertificateRecordCursor::new(self.scope, event)?);
                }
                CommittedScanEvent::Commit { .. } => {
                    let group = self
                        .pending_group
                        .take()
                        .context("committed certificate transaction is empty")?;
                    let first = group
                        .first()
                        .context("empty authenticated certificate group")?;
                    if let Some(previous) = self.previous_certificate {
                        ensure!(
                            first.serial >= previous.serial && first.epoch >= previous.epoch,
                            "certificates are not in monotonic commit order"
                        );
                    }
                    self.previous_certificate = group.last().copied();
                    self.committed_group = Some(group.into_iter());
                }
            }
            return Ok(());
        }
        match event {
            CommittedScanEvent::Begin { .. } => self.application = false,
            CommittedScanEvent::Entry {
                entry,
                position,
                publication,
            } => {
                // Preserve recovery's classification by the transaction's last
                // emitted entry, including mixed-role transactions.
                self.application = entry.role()? != TxLogEntryRole::Gc;
                if entry.role()? == TxLogEntryRole::Gc {
                    self.gc_record = Some(GcRecordValidationCursor::new(
                        self.scope,
                        self.stream,
                        event,
                    )?);
                }
                if entry.role()? == TxLogEntryRole::TObjectPub {
                    let ordinal = self.ordinal;
                    self.ordinal = ordinal
                        .checked_add(1)
                        .context("publication observation count overflow")?;
                    self.result.publications.insert(ordinal, event);
                }
                if entry.role()? == TxLogEntryRole::TMemoryUndo {
                    let ordinal = self.ordinal;
                    self.ordinal = ordinal
                        .checked_add(1)
                        .context("undo observation count overflow")?;
                    self.result.committed_undo.insert(ordinal, event);
                }
                if entry.role()? == TxLogEntryRole::TObjectPub
                    && is_application_log_stream(self.stream)
                    && let Ok((_, object)) = unpack_object_granule_id(entry.logical_id)
                {
                    let raw = copy_origins::OrdinaryCopyOrigin {
                        region: self.scope.region,
                        publication,
                        position,
                        entry,
                    };
                    if let Some(old) = self.result.ordinary.insert((object, entry.version), raw) {
                        ensure!(
                            old == raw,
                            "distinct committed ordinary origins for object {object} version {}",
                            entry.version
                        );
                    }
                }
            }
            CommittedScanEvent::Commit { txid, after } => {
                if self.application {
                    self.result.application_commits = self
                        .result
                        .application_commits
                        .checked_add(1)
                        .context("retained application count overflow")?;
                }
                ensure!(
                    after.stream == self.stream
                        && after.incarnation.high == self.scope.incarnation_high
                        && after.incarnation.low == self.scope.incarnation_low,
                    "retained committed boundary scope mismatch"
                );
                self.result.last = Some(ClosedLogPosition {
                    region: self.scope.region,
                    stream: self.stream,
                    incarnation_high: self.scope.incarnation_high,
                    incarnation_low: self.scope.incarnation_low,
                    log_block: after.block,
                    log_generation: after.generation,
                    block_sequence: after.sequence,
                    next_entry: after.entry,
                    final_txid: txid,
                });
            }
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<RetainedStreamMetadata> {
        ensure!(!self.poisoned && self.done, "retained stream is incomplete");
        Ok(self.result)
    }
}

#[cfg(test)]
mod tests;
