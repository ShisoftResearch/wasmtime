//! Selected v4 endpoint authority. Constructors remain in read_selected; raw
//! descriptors and successful writer transition checks confer no capabilities.
use super::*;

impl SelectedStreamReplay {
    pub(crate) fn baseline_application_commits(&self) -> u64 {
        self.baseline_commits
    }
    pub(crate) fn is_discharged(&self) -> bool {
        self.kind == StreamReplayKind::Discharged
    }
    pub(crate) fn validate_selected(
        &self,
        bundle: &ValidatedControlBundle,
        view: &BlockRegionBackendView<'_>,
    ) -> Result<()> {
        ensure!(
            self.batch == bundle.id()
                && bundle
                    .replay_stream(self.scope, self.stream)?
                    .is_some_and(|p| core::ptr::eq(p, self)),
            "replay plan belongs to another selected bundle"
        );
        let inc = view.storage_incarnation()?;
        ensure!(
            inc.high == self.scope.incarnation_high && inc.low == self.scope.incarnation_low,
            "selected replay scope changed"
        );
        let empty = PhysicalStream::default();
        let physical = bundle
            .inventory(self.scope)?
            .streams
            .get(&self.stream)
            .unwrap_or(&empty);
        self.validate_log_snapshot(view, physical)?;
        if let ReplayEvidence::Known { captured_index, .. } = self.evidence {
            bundle.validate_stream(view, &bundle.contract.streams[captured_index], physical)?;
        }
        Ok(())
    }
    pub(crate) fn maintenance_start(
        &self,
        bundle: &ValidatedControlBundle,
        view: &BlockRegionBackendView<'_>,
    ) -> Result<Option<CertifiedPrefixStart>> {
        self.validate_selected(bundle, view)?;
        bundle
            .maintenance_prefix(self.scope, self.stream)?
            .map(|_| CertifiedPrefixStart::from_bundle(bundle, self.scope, self.stream))
            .transpose()
    }
}
impl ValidatedControlBundle {
    pub(crate) fn envelope(&self) -> &ControlEnvelope {
        &self.envelope
    }
    pub(crate) fn maintenance_prefix(
        &self,
        scope: ControlScope,
        stream: u32,
    ) -> Result<Option<&MaintenancePrefix>> {
        self.inventory(scope)?;
        Ok(self.stream(scope, stream).and_then(|s| match &s.state {
            CapturedStreamState::SupersededPrefix(p) => Some(p),
            _ => None,
        }))
    }
    pub(crate) fn pgc_supersession(
        &self,
        scope: ControlScope,
    ) -> Result<Option<&MaintenancePrefix>> {
        self.maintenance_prefix(scope, PAGED_GC_STREAM)
    }

    /// A complete selected carrier closure cannot retire any of its own records.
    /// The current physical positions, not caller claims, must be beyond cuts.
    pub(super) fn validate_current_authority(&self, reader: &GcPageReader) -> Result<()> {
        for s in &self.contract.streams {
            let CapturedStreamState::SupersededPrefix(p) = &s.state else {
                continue;
            };
            ensure!(
                self.contract.dependencies == CaptureDependencyPolicy::RetainImmutableLayouts,
                "maintenance supersession lacks dependency mode"
            );
            match p.replacement {
                MaintenanceReplacement::Pgc { through_epoch } => {
                    ensure!(
                        self.floors
                            .get(&s.scope)
                            .context("PGC scope lacks floors")?
                            .next_gc_epoch
                            > through_epoch,
                        "PGC reset epoch floor too low"
                    );
                    reader.with_region_view(s.scope.region, |view| {
                        let empty = PhysicalStream::default();
                        let physical = self
                            .inventory(s.scope)?
                            .streams
                            .get(&s.stream)
                            .unwrap_or(&empty);
                        for b in physical
                            .logs
                            .iter()
                            .filter(|b| b.sequence < p.endpoint.next_log_sequence)
                        {
                            let h = view.log_block_header(b.block)?;
                            for i in 0..h.entry_count {
                                let e = view.log_block_entry(b.block, i)?;
            #[cfg(test)]
            crate::runtime::transaction::recovery_measurement::native(|n, valid| crate::runtime::transaction::recovery_measurement::increment(&mut n.supersession_entry_visits, valid));
                                ensure!(
                                    e.role()? == TxLogEntryRole::Gc
                                        && e.logical_id <= through_epoch,
                                    "PGC supersession omits observed epoch"
                                );
                            }
                        }
                        Ok(())
                    })?;
                }
                MaintenanceReplacement::PreviousControl
                | MaintenanceReplacement::PreviousCarriers => {
                    // The API selects one publisher. Cross-publisher old heads
                    // need explicit global selection before they can be erased.
                    ensure!(
                        s.scope == self.id().scope,
                        "control history replacement requires selected publisher scope"
                    );
                    reader.with_region_view(s.scope.region, |view| {
                        match p.replacement {
                            MaintenanceReplacement::PreviousControl => protect_record(
                                view,
                                p,
                                self.selected_seal.position,
                                self.selected_seal.entry,
                            )?,
                            MaintenanceReplacement::PreviousCarriers => {
                                for a in &self.selected_carriers {
                                    a.validate(view)?;
                                    protect_record(view, p, a.position, a.entry)?;
                                }
                            }
                            _ => unreachable!(),
                        }
                        Ok(())
                    })?;
                }
            }
        }
        Ok(())
    }
}
fn protect_record(
    view: &BlockRegionBackendView<'_>,
    p: &MaintenancePrefix,
    position: ReplayPosition,
    entry: TxLogEntry,
) -> Result<()> {
    ensure!(
        position.sequence >= p.endpoint.next_log_sequence,
        "selected control closure overlaps retired log prefix"
    );
    ensure!(
        (entry.tx_meta >> 1) >= p.endpoint.next_txid,
        "selected control transaction precedes preserved attempt floor"
    );
    let m = view.block_meta(entry.data_block)?;
    let h = view.data_chunk_header(m.chunk_start)?;
    ensure!(
        h.chunk_seq >= p.endpoint.next_object_data_sequence,
        "selected control closure overlaps retired data prefix"
    );
    Ok(())
}

pub(super) fn origin_before(
    block: u32,
    generation: u32,
    sequence: u32,
    entry: u32,
    end: ControlLogPosition,
) -> Result<bool> {
    if sequence < end.sequence {
        return Ok(true);
    }
    if sequence > end.sequence {
        return Ok(false);
    }
    ensure!(
        block == end.block && generation == end.generation,
        "copy origin differs from discharged boundary identity"
    );
    Ok(entry
        .checked_add(1)
        .context("origin final entry overflow")?
        <= end.entry)
}

/// Preservation preflight only. The complete producer must additionally derive
/// raw endpoint/undo discharge and current graph coverage from actual storage.
pub(super) fn validate_endpoint_transition(
    old: &CapturedStream,
    new: &CapturedStream,
) -> Result<bool> {
    if let CapturedStreamState::Abandoned(a) = &old.state {
        ensure!(
            matches!(&new.state,CapturedStreamState::Abandoned(b) if a==b),
            "abandoned stream became appendable or changed identity"
        );
        return Ok(true);
    }
    let Some(end) = new.state.endpoint() else {
        ensure!(
            old.state.endpoint().is_none(),
            "superseded endpoint reverted to retained history"
        );
        return Ok(false);
    };
    ensure!(
        end.next_txid >= old.state.next_txid_floor()
            && end.application_commits >= old.state.application_commits(),
        "endpoint count or txid floor regressed"
    );
    let old_position = match &old.state {
        CapturedStreamState::Closed(c) => Some(c.closed),
        CapturedStreamState::GenesisRetained {
            first_log,
            next_log_sequence,
            ..
        } => {
            ensure!(
                end.next_log_sequence >= *next_log_sequence,
                "endpoint loses genesis log floor"
            );
            *first_log
        }
        CapturedStreamState::SupersededPrefix(p) => {
            ensure!(
                end.next_log_sequence >= p.endpoint.next_log_sequence,
                "maintenance endpoint log floor regressed"
            );
            let CapturedStreamState::SupersededPrefix(q) = &new.state else {
                bail!("maintenance changed endpoint kind")
            };
            match (p.replacement, q.replacement) {
                (
                    MaintenanceReplacement::Pgc { through_epoch: a },
                    MaintenanceReplacement::Pgc { through_epoch: b },
                ) => ensure!(b >= a, "PGC supersession epoch regressed"),
                (a, b) => ensure!(a == b, "maintenance replacement changed kind"),
            }
            if p.endpoint == q.endpoint {
                ensure!(
                    p.resume == q.resume,
                    "unchanged maintenance endpoint changed successor"
                );
            }
            p.endpoint.last_log
        }
        CapturedStreamState::Abandoned(_) => unreachable!(),
    };
    if let Some(a) = old_position {
        let b = end
            .last_log
            .context("endpoint lost previous log position")?;
        ensure!(
            (b.sequence, b.entry) >= (a.sequence, a.entry),
            "endpoint position regressed"
        );
        if a.sequence == b.sequence {
            ensure!(
                a.block == b.block && a.generation == b.generation,
                "endpoint replaced captured log identity"
            );
        }
    }
    if let (CapturedStreamState::Closed(a), CapturedStreamState::Abandoned(b)) =
        (&old.state, &new.state)
    {
        let committed = b
            .last_committed
            .context("abandoned endpoint lost committed prefix")?;
        ensure!(
            (committed.position.sequence, committed.position.entry)
                >= (a.closed.sequence, a.closed.entry),
            "abandoned endpoint lost last commit"
        );
        if committed.position.sequence == a.closed.sequence {
            ensure!(
                committed.position.block == a.closed.block
                    && committed.position.generation == a.closed.generation,
                "abandoned prefix commit identity changed"
            );
        }
        if committed.position == a.closed {
            ensure!(
                committed.txid == a.final_txid && end.application_commits == a.application_commits,
                "unchanged abandoned commit changed count/txid"
            );
        } else {
            ensure!(
                end.application_commits > a.application_commits,
                "advanced abandoned commit did not increase count"
            );
        }
    }
    Ok(true)
}
