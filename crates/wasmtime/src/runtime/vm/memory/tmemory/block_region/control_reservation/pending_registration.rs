//! immutable registration and actual physical rediscovery support.
//! Observations here are deliberately NOT durable outcome/retirement proofs.
use super::pending_transport::PendingNativeTransport;
use super::*;

pub(in super::super) struct PendingRegionBaseline {
    pub(in super::super) scope: ControlScope,
    pub(in super::super) backing: StorageCoordinationKey,
    pub(in super::super) revision: AppendPolicyRevision,
    pub(in super::super) policy: Option<Arc<append_policy::RegionAppendPolicy>>,
    pub(in super::super) transport: PendingNativeTransport,
}

#[derive(Clone, Copy, Debug, Default)]
pub(in super::super) struct PendingCursorHint {
    pub(in super::super) next_extent: usize,
    pub(in super::super) next_record: usize,
    pub(in super::super) in_flight: bool,
}

/// Floors survive rejection in this process, even for reservations whose final
/// count acknowledgment was lost. These are observations, not commit authority.
pub(in super::super) struct PendingAllocationFloors {
    pub(in super::super) next_control_serial: u64,
    pub(in super::super) next_attempt_nonce: u64,
    pub(in super::super) next_txid: BTreeMap<(u32, u32), u32>,
    pub(in super::super) next_sequence: BTreeMap<(u32, u32), u32>,
}

pub(in super::super) struct PendingControlRegistration {
    pub(in super::super) cohort: Arc<ControlCohortPlan>,
    pub(in super::super) reader: crate::runtime::transaction::persist::GcPageReader,
    pub(in super::super) regions: Vec<PendingRegionBaseline>,
    pub(in super::super) floors: PendingAllocationFloors,
    cursor: std::sync::Mutex<PendingCursorHint>,
}

#[derive(Clone, Copy)]
pub(in super::super) enum PendingFinalSlotObservation {
    Uninitialized,
    AbsentCount(LogBlockHeader),
    ExpectedCount(LogBlockHeader),
}
/// The caller must stabilize the corresponding exact headers and perform full
/// semantic validation on the projected cohort before constructing an outcome.
pub(in super::super) enum PendingSealObservation {
    Expected {
        seal: super::super::super::recovery::control::ControlSeal,
    },
    Absent {
        previous: Option<super::super::super::recovery::control::ControlSeal>,
        slot: PendingFinalSlotObservation,
    },
}

impl PendingControlRegistration {
    /// Called after every reservation preflight, before taking the caller's
    /// barrier or starting I/O. All retained transport is from actual natives.
    pub(in super::super) fn new(
        cohort: Arc<ControlCohortPlan>,
        reader: crate::runtime::transaction::persist::GcPageReader,
        participants: &[ControlReservationRegion<'_>],
        revisions: &[(ControlScope, AppendPolicyRevision)],
    ) -> Result<Arc<Self>> {
        ensure!(
            participants.len() == cohort.regions.len()
                && revisions.len() == participants.len()
                && reader.region_count()? as usize == participants.len(),
            "pending registration lacks full cohort"
        );
        let mut regions = Vec::with_capacity(participants.len());
        let mut seen = BTreeSet::new();
        for (region, (expected_scope, revision)) in revisions.iter().enumerate() {
            let plan = cohort
                .regions
                .get(&(region as u32))
                .context("pending region plan absent")?;
            ensure!(
                plan.scope == *expected_scope,
                "pending baseline scope differs from plan"
            );
            let participant = participants
                .iter()
                .find(|p| p.input().region == region as u32)
                .context("pending native participant absent")?;
            let (slot, transport) = match participant {
                ControlReservationRegion::File { native, .. } => (
                    native.raw_append_policy_slot()?.clone(),
                    PendingNativeTransport::capture_file(native),
                ),
                ControlReservationRegion::Dax { native, .. } => (
                    native.raw_append_policy_slot()?.clone(),
                    PendingNativeTransport::capture_dax(native),
                ),
            };
            let backing = transport.backing()?;
            ensure!(
                seen.insert(backing.clone()) && slot.revision()? == *revision,
                "pending registration repeats backing or changed revision"
            );
            reader.with_region_view(region as u32, |view| {
                let inc = view.storage_incarnation()?;
                ensure!(
                    inc.high == expected_scope.incarnation_high
                        && inc.low == expected_scope.incarnation_low
                        && view
                            .mapped_region_source()
                            .context("pending reader lacks mapping")?
                            .storage_coordination_key()?
                            == backing,
                    "pending registration reader differs from native backing/scope"
                );
                Ok(())
            })?;
            regions.push(PendingRegionBaseline {
                scope: *expected_scope,
                backing,
                revision: *revision,
                policy: participant.policy()?,
                transport,
            });
        }
        let old = regions[0].policy.as_ref().map(|p| p.selected().envelope());
        ensure!(
            regions
                .iter()
                .all(|r| r.policy.as_ref().map(|p| p.selected().envelope()) == old),
            "pending original selected authorities disagree"
        );
        let mut next_txid = BTreeMap::new();
        for record in cohort.publication.records() {
            let next = record
                .txid()
                .checked_add(1)
                .context("pending transaction frontier overflow")?;
            next_txid
                .entry((record.scope().region, record.stream()))
                .and_modify(|n: &mut u32| *n = (*n).max(next))
                .or_insert(next);
        }
        let mut next_sequence = BTreeMap::new();
        for (&region, plan) in &cohort.regions {
            for claim in &plan.claims {
                let next = claim
                    .sequence
                    .checked_add(1)
                    .context("pending role frontier overflow")?;
                next_sequence
                    .entry((region, claim.stream))
                    .and_modify(|n: &mut u32| *n = (*n).max(next))
                    .or_insert(next);
            }
        }
        let floors = PendingAllocationFloors {
            next_control_serial: cohort
                .publication
                .id()
                .serial
                .checked_add(1)
                .context("pending serial frontier overflow")?,
            next_attempt_nonce: cohort
                .publication
                .id()
                .nonce
                .checked_add(1)
                .context("pending nonce frontier overflow")?,
            next_txid,
            next_sequence,
        };
        Ok(Arc::new(Self {
            cohort,
            reader,
            regions,
            floors,
            cursor: std::sync::Mutex::new(PendingCursorHint::default()),
        }))
    }
    /// Diagnostics only. Never skip physical/semantic validation using this hint.
    pub(in super::super) fn cursor_hint(&self) -> PendingCursorHint {
        *self.cursor.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(in super::super) fn note_cursor(&self, hint: PendingCursorHint) {
        *self.cursor.lock().unwrap_or_else(|e| e.into_inner()) = hint;
    }
    pub(in super::super) fn original_selected(&self) -> Option<&ValidatedControlBundle> {
        self.regions[0].policy.as_ref().map(|p| p.selected())
    }
    /// Whole-image preflight. Only this plan's original/activated identities may
    /// differ; unrelated metadata changes fail before repair or reclamation.
    pub(in super::super) fn validate_span_preimages(&self) -> Result<()> {
        for (&region, plan) in &self.cohort.regions {
            self.reader.with_region_view(region, |view| {
                ensure!(
                    view.num_blocks() == plan.original_metas.len(),
                    "pending geometry changed"
                );
                for (block, original) in plan.original_metas.iter().enumerate() {
                    let actual = view.block_meta(u32::try_from(block)?)?;
                    if let Some(claim) = plan.claims.iter().find(|c| {
                        c.start as usize <= block && block < c.start as usize + c.blocks as usize
                    }) {
                        let activated = BlockMeta::active(
                            claim.kind,
                            claim.generation,
                            claim.stream,
                            claim.start,
                            claim.blocks,
                        );
                        ensure!(
                            actual == *original || actual == activated,
                            "pending claim identity changed"
                        );
                    } else {
                        ensure!(
                            actual == *original,
                            "metadata outside pending claims changed"
                        );
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }
    fn final_geometry(
        &self,
    ) -> Result<(u32, ControlExtentClaim, ControlRecordPlacement, TxLogEntry)> {
        let ordinal = self
            .cohort
            .publication
            .records()
            .len()
            .checked_sub(1)
            .context("pending plan lacks final seal")?;
        let record = &self.cohort.publication.records()[ordinal];
        ensure!(
            record.kind()
                == crate::runtime::transaction::persist::gc_control_writer::ControlRecordKind::Seal,
            "pending plan final record is not seal"
        );
        let region = record.scope().region;
        let plan = &self.cohort.regions[&region];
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
                .context("pending final LP address overflow")?,
            u32::try_from(at.data_offset % BLOCK_SIZE)?,
        );
        expected.set_role(lp.role());
        expected.set_data_block_generation(data.generation)?;
        expected.seal_crc32();
        Ok((region, log, at, expected))
    }
    /// Log-only discovery does not dereference unrelated partially initialized
    /// data extents. A counted malformed/different final LP is never absence.
    pub(in super::super) fn observe_seal(&self) -> Result<PendingSealObservation> {
        let (region, claim, at, expected) = self.final_geometry()?;
        self.reader.with_region_view(region, |view| {
            let meta = view.block_meta(claim.start)?;
            let activated = BlockMeta::active(
                claim.kind,
                claim.generation,
                claim.stream,
                claim.start,
                claim.blocks,
            );
            let slot = if meta == activated {
                let header = view.log_block_header(claim.start)?;
                ensure!(
                    header.magic == LOG_BLOCK_MAGIC
                        && header.stream_id == claim.stream
                        && header.block_seq == claim.sequence
                        && header.next_block == NO_NEXT_BLOCK,
                    "pending final log header identity changed"
                );
                if header.entry_count == at.log_entry {
                    PendingFinalSlotObservation::AbsentCount(header)
                } else {
                    ensure!(
                        header.entry_count
                            == at
                                .log_entry
                                .checked_add(1)
                                .context("pending final count overflow")?
                            && view.log_block_entry(claim.start, at.log_entry)? == expected,
                        "pending final counted LP is malformed or different"
                    );
                    PendingFinalSlotObservation::ExpectedCount(header)
                }
            } else {
                ensure!(
                    meta == self.cohort.regions[&region].original_metas[claim.start as usize],
                    "pending final log allocation changed"
                );
                PendingFinalSlotObservation::Uninitialized
            };
            let mut cursor = super::super::super::recovery::control::ControlSealCursor::default();
            while !cursor.step(view, region, 256)? {}
            let latest = cursor.latest()?;
            match slot {
                PendingFinalSlotObservation::ExpectedCount(_) => {
                    let seal = latest.context("pending expected final seal is not selected")?;
                    let p = seal.position();
                    ensure!(
                        p.block == claim.start
                            && p.generation == claim.generation
                            && p.sequence == claim.sequence
                            && p.entry == at.log_entry
                            && p.stream == claim.stream
                            && seal.entry() == expected
                            && seal.read_envelope(view, region)?
                                == *self.cohort.publication.envelope(),
                        "pending selected seal differs from exact expected publication"
                    );
                    Ok(PendingSealObservation::Expected { seal })
                }
                slot => {
                    match (latest, self.original_selected()) {
                        (Some(seal), Some(old)) => ensure!(
                            seal.read_envelope(view, region)? == *old.envelope(),
                            "pending absence has a different newest authority"
                        ),
                        (None, None) => {}
                        _ => bail!("pending absence lost original selected authority"),
                    }
                    Ok(PendingSealObservation::Absent {
                        previous: latest,
                        slot,
                    })
                }
            }
        })
    }
}
