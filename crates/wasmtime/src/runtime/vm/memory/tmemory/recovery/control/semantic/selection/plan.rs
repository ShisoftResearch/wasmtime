//! Per-stream descriptor, raw endpoint and provisional-entry validation.
use super::read::{BlockMeta, LogBlockHeader, MetadataRead};
use super::*;

#[derive(Clone, Copy, Debug)]
enum Phase {
    Scope,
    Next,
    Meta,
    Header,
    Entry,
    Certified,
    Done,
}
#[derive(Debug)]
pub(super) struct PlanCursor {
    plan: SelectedStreamReplay,
    captured: Option<CapturedStream>,
    phase: Phase,
    read: MetadataRead,
    ordinal: usize,
    entry: u32,
    meta: Option<BlockMeta>,
    header: Option<LogBlockHeader>,
    previous: Option<u32>,
    tail_previous: Option<u32>,
    required_found: bool,
    builder: Option<CertifiedReplayCursorBuilder>,
    cursor: Option<CommittedStreamCursor>,
}
impl PlanCursor {
    pub(super) fn new(
        id: ControlBatchId,
        scope: ControlScope,
        stream: u32,
        captured: Option<(usize, &CapturedStream)>,
        physical: &PhysicalStream,
    ) -> Result<Self> {
        let (evidence, kind, baseline, builder) = if let Some((index, c)) = captured {
            let claim = match &c.state {
                CapturedStreamState::Closed(cut) if namespace(stream)? == Namespace::Eligible => {
                    Some(SelectionReplayClaim {
                        id,
                        cut: cut.clone(),
                    })
                }
                _ => None,
            };
            let start = claim
                .as_ref()
                .map(CertifiedStreamStart::from_selection)
                .transpose()?;
            let builder = claim
                .map(CertifiedReplayCursorBuilder::from_selection)
                .transpose()?;
            (
                ReplayEvidence::Known {
                    captured_index: index,
                    start,
                },
                if c.state.is_abandoned() {
                    StreamReplayKind::Discharged
                } else if namespace(stream)? == Namespace::Retained {
                    StreamReplayKind::Maintenance
                } else {
                    StreamReplayKind::Known
                },
                c.state.application_commits(),
                builder,
            )
        } else {
            (
                ReplayEvidence::BornUntrimmed,
                StreamReplayKind::BornUntrimmed,
                0,
                None,
            )
        };
        if let Some((_, c)) = captured {
            if let CapturedStreamState::GenesisRetained {
                first_log: Some(anchor),
                ..
            } = &c.state
            {
                let first = physical
                    .logs
                    .first()
                    .context("retained genesis anchor missing")?;
                ensure!(
                    first.block == anchor.block
                        && first.generation == anchor.generation
                        && first.sequence == 0,
                    "retained genesis anchor changed"
                );
            }
        }
        Ok(Self {
            plan: SelectedStreamReplay {
                scope,
                stream,
                batch: id,
                evidence,
                log_entry_counts: Vec::with_capacity(physical.logs.len()),
                kind,
                baseline_commits: baseline,
            },
            captured: captured.map(|(_, c)| c.clone()),
            phase: Phase::Scope,
            read: MetadataRead::default(),
            ordinal: 0,
            entry: 0,
            meta: None,
            header: None,
            previous: None,
            tail_previous: None,
            required_found: false,
            builder,
            cursor: None,
        })
    }
    fn endpoint(&self) -> Option<(&CapturedEndpoint, Option<MaintenanceResume>)> {
        self.captured.as_ref().and_then(|c| match &c.state {
            CapturedStreamState::Abandoned(a) => Some((&a.endpoint, None)),
            CapturedStreamState::SupersededPrefix(p) => Some((&p.endpoint, Some(p.resume))),
            _ => None,
        })
    }
    pub(super) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        physical: &PhysicalStream,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let mut p = SourcePreparation::default();
        while p.work < budget.work && !matches!(self.phase, Phase::Done) {
            if matches!(self.phase, Phase::Certified) {
                if p.bytes == budget.bytes {
                    break;
                }
                let more = self.builder.as_mut().unwrap().step_ranged(
                    view,
                    physical,
                    ReadBudget {
                        bytes: budget.bytes - p.bytes,
                        work: budget.work - p.work,
                    },
                )?;
                p.bytes += more.bytes;
                p.work += more.operations as u64;
                if more.status == ScanStatus::Exhausted {
                    self.cursor = Some(self.builder.take().unwrap().finish()?);
                    self.phase = Phase::Done;
                }
                break;
            }
            if !matches!(self.phase, Phase::Next) && p.bytes == budget.bytes {
                break;
            }
            p.bytes += self.unit(view, physical, budget.bytes - p.bytes)?;
            p.work += 1;
        }
        p.done = matches!(self.phase, Phase::Done);
        Ok(p)
    }
    fn unit(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        physical: &PhysicalStream,
        bytes: u64,
    ) -> Result<u64> {
        match self.phase {
            Phase::Scope => {
                let (n, done) = self.read.scope(view, self.plan.scope, bytes)?;
                if done {
                    self.phase = Phase::Next;
                }
                Ok(n)
            }
            Phase::Next => {
                if self.ordinal == physical.logs.len() {
                    if let Some((end, resume)) = self.endpoint() {
                        ensure!(
                            !matches!(resume, Some(MaintenanceResume::RequiredTail(_)))
                                || self.required_found,
                            "required maintenance successor missing"
                        );
                        if resume.is_none() {
                            ensure!(
                                physical.next_object_sequence <= end.next_object_data_sequence
                                    && physical.next_undo_sequence <= end.next_undo_data_sequence,
                                "abandoned stream has new data allocation"
                            );
                        }
                    }
                    self.phase = if self.builder.is_some() {
                        Phase::Certified
                    } else {
                        Phase::Done
                    };
                } else {
                    self.phase = Phase::Meta;
                }
                Ok(0)
            }
            Phase::Meta => {
                let a = physical.logs[self.ordinal];
                let (n, m) = self.read.meta(view, a.block, bytes)?;
                if let Some(m) = m {
                    self.meta = Some(m);
                    self.phase = Phase::Header;
                }
                Ok(n)
            }
            Phase::Header => {
                let a = physical.logs[self.ordinal];
                let (n, h) = self.read.log(view, a.block, bytes)?;
                if let Some(h) = h {
                    let m = self.meta.unwrap();
                    ensure!(
                        m.is_active_or_sealed()?
                            && m.kind()? == BlockKind::Log
                            && m.owner_thread == self.plan.stream
                            && m.generation == a.generation
                            && m.chunk_start == a.block
                            && m.chunk_blocks == 1
                            && h.magic == LOG_BLOCK_MAGIC
                            && h.stream_id == self.plan.stream
                            && h.block_seq == a.sequence,
                        "replay log identity changed after selection"
                    );
                    ensure!(
                        h.entry_count as usize
                            <= view
                                .block_size()
                                .checked_sub(size_of::<LogBlockHeader>())
                                .context("selected log header exceeds block")?
                                / size_of::<TxLogEntry>(),
                        "endpoint entry count exceeds block"
                    );
                    if self.captured.is_none()
                        || matches!(
                            self.captured.as_ref().unwrap().state,
                            CapturedStreamState::GenesisRetained { .. }
                        )
                    {
                        ensure!(
                            self.previous
                                .map_or(a.sequence == 0, |prev| prev.checked_add(1)
                                    == Some(a.sequence)),
                            "untrimmed birth/genesis log sequence gap"
                        );
                    }
                    if let Some((end, resume)) = self.endpoint() {
                        let end = end.clone();
                        if a.sequence < end.next_log_sequence {
                            let last = end
                                .last_log
                                .context("log exists below unallocated endpoint")?;
                            if a.sequence == last.sequence {
                                ensure!(
                                    a.block == last.block
                                        && a.generation == last.generation
                                        && h.entry_count == last.entry,
                                    "captured raw endpoint changed"
                                );
                            }
                        } else {
                            let resume = resume.context("abandoned stream has a future writer")?;
                            ensure!(
                                self.tail_previous
                                    .map_or(a.sequence == end.next_log_sequence, |prev| prev
                                        .checked_add(1)
                                        == Some(a.sequence)),
                                "maintenance tail missing successor or has sequence gap"
                            );
                            if let MaintenanceResume::RequiredTail(expected) = resume {
                                if a.sequence == expected.sequence {
                                    ensure!(
                                        a.block == expected.block
                                            && a.generation == expected.generation,
                                        "maintenance successor reused"
                                    );
                                    self.required_found = true;
                                }
                            }
                            self.tail_previous = Some(a.sequence);
                        }
                    }
                    self.plan.log_entry_counts.push(h.entry_count);
                    self.previous = Some(a.sequence);
                    self.header = Some(h);
                    self.entry = 0;
                    if self.endpoint().is_some() {
                        self.phase = Phase::Entry;
                    } else {
                        self.ordinal += 1;
                        self.phase = Phase::Next;
                    }
                }
                Ok(n)
            }
            Phase::Entry => {
                let h = self.header.unwrap();
                if self.entry == h.entry_count {
                    self.ordinal += 1;
                    self.phase = Phase::Next;
                    return Ok(0);
                }
                let a = physical.logs[self.ordinal];
                let incarnation = self.read.region.unwrap().storage_incarnation;
                let position = ReplayPosition {
                    incarnation,
                    stream: self.plan.stream,
                    block: a.block,
                    generation: a.generation,
                    sequence: a.sequence,
                    entry: self.entry,
                };
                let (n, e) = self.read.entry(view, position, bytes)?;
                if let Some(e) = e {
                    #[cfg(test)]
                    crate::runtime::transaction::recovery_measurement::native(|n, valid| {
                        crate::runtime::transaction::recovery_measurement::increment(
                            &mut n.endpoint_entry_visits,
                            valid,
                        )
                    });
                    ensure!(e.validate_crc32(), "endpoint log CRC mismatch");
                    e.role()?;
                    let (end, _) = self.endpoint().unwrap();
                    if a.sequence < end.next_log_sequence {
                        ensure!(
                            (e.tx_meta >> 1) < end.next_txid,
                            "endpoint txid floor omits observed attempt"
                        );
                        if let Some(CapturedStream {
                            state:
                                CapturedStreamState::SupersededPrefix(MaintenancePrefix {
                                    replacement: MaintenanceReplacement::Pgc { through_epoch },
                                    ..
                                }),
                            ..
                        }) = &self.captured
                        {
                            #[cfg(test)]
                            crate::runtime::transaction::recovery_measurement::native(
                                |n, valid| {
                                    crate::runtime::transaction::recovery_measurement::increment(
                                        &mut n.supersession_entry_visits,
                                        valid,
                                    )
                                },
                            );
                            ensure!(
                                e.role()? == TxLogEntryRole::Gc && e.logical_id <= *through_epoch,
                                "PGC supersession omits observed epoch"
                            );
                        }
                    }
                    self.entry += 1;
                }
                Ok(n)
            }
            Phase::Certified | Phase::Done => unreachable!(),
        }
    }
    pub(super) fn finish(
        mut self,
    ) -> Result<(SelectedStreamReplay, Option<CommittedStreamCursor>)> {
        ensure!(
            matches!(self.phase, Phase::Done),
            "selected plan incomplete"
        );
        if closed_cuts::is_application_log_stream(self.plan.stream)
            && !self.plan.is_discharged()
            && self.cursor.is_none()
        {
            let scope = self.plan.scope;
            self.cursor = Some(CommittedStreamCursor::new(
                super::super::super::super::super::durable_log::StorageIncarnation {
                    high: scope.incarnation_high,
                    low: scope.incarnation_low,
                },
                self.plan.stream,
            ));
        }
        Ok((self.plan, self.cursor))
    }
}
