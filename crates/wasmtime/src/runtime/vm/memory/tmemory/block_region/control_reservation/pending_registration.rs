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

pub(in super::super) struct PendingControlRegistration {
    pub(in super::super) cohort: Arc<ControlCohortPlan>,
    pub(in super::super) reader: crate::runtime::transaction::persist::GcPageReader,
    pub(in super::super) regions: Vec<PendingRegionBaseline>,
    cursor: std::sync::Mutex<PendingCursorHint>,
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
        // Refuse a publication whose frontiers would overflow, before any I/O:
        // recovery could not order a successor past them. (These checks used
        // to be a side effect of computing allocation floors nothing read.)
        for record in cohort.publication.records() {
            record
                .txid()
                .checked_add(1)
                .context("pending transaction frontier overflow")?;
        }
        for plan in cohort.regions.values() {
            for claim in &plan.claims {
                claim
                    .sequence
                    .checked_add(1)
                    .context("pending role frontier overflow")?;
            }
        }
        let id = cohort.publication.id();
        id.serial
            .checked_add(1)
            .context("pending serial frontier overflow")?;
        id.nonce
            .checked_add(1)
            .context("pending nonce frontier overflow")?;
        Ok(Arc::new(Self {
            cohort,
            reader,
            regions,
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
}
