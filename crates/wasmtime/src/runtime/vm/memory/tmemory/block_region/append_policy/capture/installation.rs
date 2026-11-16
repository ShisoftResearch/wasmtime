//! A prepared, all-participant installation. No I/O occurs during commit.
use super::*;
use crate::runtime::transaction::PreparedControlRuntimeAuthority;
use crate::runtime::vm::block_region::{ControlRegionWriter, VerifiedControlPublication};

struct PreparedRegion<'a> {
    writer: ControlRegionWriter<'a>,
    policy: Arc<RegionAppendPolicy>,
    streams: BTreeMap<u32, StreamState>,
    revision: AppendPolicyRevision,
}

pub(in super::super::super) struct PreparedInstallParts<'a> {
    regions: Vec<PreparedRegion<'a>>,
    revisions: Vec<(ControlScope, AppendPolicyRevision)>,
}

pub(crate) struct PreparedControlInstall<'gc, 'a> {
    verified: VerifiedControlPublication<'gc>,
    regions: Vec<PreparedRegion<'a>>,
    revisions: Vec<(ControlScope, AppendPolicyRevision)>,
}
impl<'gc, 'a> PreparedControlInstall<'gc, 'a> {
    pub(in super::super::super) fn prepare_parts(
        barrier: &CaptureBarrier<'gc>,
        reader: &GcPageReader,
        selected: Arc<ValidatedControlBundle>,
        writers: Vec<ControlRegionWriter<'a>>,
    ) -> Result<PreparedInstallParts<'a>> {
        barrier.validate_reader(reader)?;
        ensure!(
            writers.len() == barrier.participants.len()
                && selected.contract().regions.len() == writers.len(),
            "control install requires every actual cohort writer"
        );
        let mut regions = Vec::with_capacity(writers.len());
        let mut revisions = Vec::with_capacity(writers.len());
        for ((writer, p), scope) in writers
            .into_iter()
            .zip(&barrier.participants)
            .zip(&selected.contract().regions)
        {
            ensure!(
                *scope == p.scope,
                "control install selected cohort scope mismatch"
            );
            let view = match &writer {
                ControlRegionWriter::File(n) => n.view(),
                ControlRegionWriter::Dax(n) => n.view(),
            };
            barrier.validate_view(p.scope.region, &view)?;
            let policy = RegionAppendPolicy::derive(
                p.slot.backing.clone(),
                &view,
                p.scope.region,
                selected.clone(),
            )?;
            let streams = policy.refresh_states(&view)?;
            let revision = AppendPolicyRevision {
                revision: p
                    .revision
                    .revision
                    .checked_add(1)
                    .context("control installation revision exhausted")?,
                batch: Some(selected.id()),
            };
            let slot = p.slot.lock()?;
            ensure!(
                slot.revision == p.revision && !slot.recovery_required && slot.active_writers == 0,
                "control install coordinator changed"
            );
            if let Some(old) = &slot.policy {
                ensure!(
                    selected.id().scope == old.selected.id().scope
                        && selected.id().serial > old.selected.id().serial,
                    "control installation is not newer selected authority"
                );
            }
            revisions.push((p.scope, revision));
            regions.push(PreparedRegion {
                writer,
                policy,
                streams,
                revision,
            });
        }
        Ok(PreparedInstallParts { regions, revisions })
    }
    pub(in super::super::super) fn from_parts(
        verified: VerifiedControlPublication<'gc>,
        parts: PreparedInstallParts<'a>,
    ) -> Self {
        Self {
            verified,
            regions: parts.regions,
            revisions: parts.revisions,
        }
    }
    /// Release the borrowed writers/precomputed maps while preserving the exact
    /// reservation plan, reader and exclusion for the next admitted call.
    pub(crate) fn into_verified(self) -> VerifiedControlPublication<'gc> {
        self.verified
    }
    pub(crate) fn selected(&self) -> &ValidatedControlBundle {
        &self.verified.selected
    }
    pub(crate) fn projected_revisions(&self) -> &[(ControlScope, AppendPolicyRevision)] {
        &self.revisions
    }
    pub(crate) fn session(&self) -> Result<&PersistentGcCaptureSession> {
        self.verified
            .reservation
            .barrier
            .identity
            .session
            .get()
            .map(Arc::as_ref)
            .context("online control install requires owned capture session")
    }
    /// Internal callers supply only prepared local moves. Runtime admission and
    /// all slot/native locks remain held across every shared installation.
    pub(crate) fn commit_with_runtime(
        slot: &mut Option<Self>,
        prepared: PreparedControlRuntimeAuthority,
        install_local: impl FnOnce(),
    ) -> Result<()> {
        let installation = slot
            .as_mut()
            .context("prepared control installation already consumed")?;
        prepared.validate_selected(&installation.verified.selected, &installation.revisions)?;
        installation.verified.reservation.barrier.validate()?;
        let session = installation
            .verified
            .reservation
            .barrier
            .identity
            .session
            .get()
            .context("online installation lacks session")?
            .clone();
        let mut slots =
            Vec::with_capacity(installation.verified.reservation.barrier.participants.len());
        for p in &installation.verified.reservation.barrier.participants {
            slots.push(p.slot.lock()?);
        }
        let mut natives =
            Vec::with_capacity(installation.verified.reservation.barrier.participants.len());
        for p in &installation.verified.reservation.barrier.participants {
            natives.push(p.slot.native.lock()?);
        }
        for ((p, (slot, native)), region) in installation
            .verified
            .reservation
            .barrier
            .participants
            .iter()
            .zip(slots.iter().zip(&natives))
            .zip(&installation.regions)
        {
            ensure!(
                slot.revision == p.revision
                    && slot.scope == Some(p.scope)
                    && !slot.recovery_required
                    && slot.active_writers == 0
                    && native.active_total() == 0
                    && native.append_leases == 0
                    && native.capture.as_ref().is_some_and(|id| Arc::ptr_eq(
                        id,
                        &installation.verified.reservation.barrier.identity
                    ))
                    && region.policy.scope == p.scope
                    && region.policy.backing == p.slot.backing,
                "prepared control installation lost cohort exclusion or revision"
            );
        }
        ensure!(
            installation
                .verified
                .reservation
                .barrier
                .identity
                .live
                .load(Ordering::Acquire)
                == 0
                && !installation
                    .verified
                    .reservation
                    .barrier
                    .identity
                    .writer_enabled
                    .load(Ordering::Acquire),
            "preparation writer still active at installation"
        );
        let mut released_pending =
            Vec::with_capacity(installation.verified.reservation.barrier.participants.len());
        let mut native_registry = NATIVE
            .get()
            .context("native registry missing during installation")?
            .lock()
            .map_err(|_| crate::format_err!("native exclusion registry poisoned"))?;
        for p in &installation.verified.reservation.barrier.participants {
            let entry = native_registry
                .get(&p.slot.backing)
                .context("native registration missing during installation")?;
            ensure!(
                entry
                    .pending
                    .as_ref()
                    .is_none_or(|pin| Arc::ptr_eq(&pin._native, &p.slot.native)),
                "pending registration belongs to another native backing"
            );
        }
        // Runtime acquires and validates its complete read-side admission cohort
        // BEFORE invoking this closure. Everything below is an infallible swap.
        prepared.commit_with_native(&session, || {
            for ((slot, native), region) in slots
                .iter_mut()
                .zip(natives.iter_mut())
                .zip(&mut installation.regions)
            {
                match &mut region.writer {
                    ControlRegionWriter::File(n) => {
                        std::mem::swap(&mut n.streams, &mut region.streams);
                        n.append_policy_revision = region.revision;
                    }
                    ControlRegionWriter::Dax(n) => {
                        std::mem::swap(&mut n.streams, &mut region.streams);
                        n.append_policy_revision = region.revision;
                    }
                }
                // Swapping retains replaced metadata until guards are released.
                let old = slot.policy.replace(region.policy.clone());
                if let Some(old) = old {
                    region.policy = old;
                }
                slot.revision = region.revision;
                slot.scope = Some(region.policy.scope);
                slot.authority_required = true;
                slot.unsealed_verified = false;
                native.capture = None;
            }
            install_local();
            for p in &installation.verified.reservation.barrier.participants {
                if let Some(pin) = native_registry
                    .get_mut(&p.slot.backing)
                    .expect("validated native registration")
                    .pending
                    .take()
                {
                    released_pending.push(pin);
                }
            }
            installation
                .verified
                .reservation
                .barrier
                .identity
                .pending
                .store(false, Ordering::Release);
            installation.verified.reservation.barrier.armed = false;
        })?;
        drop(native_registry);
        drop(natives);
        drop(slots);
        drop(released_pending);
        drop(slot.take());
        Ok(())
    }
}
