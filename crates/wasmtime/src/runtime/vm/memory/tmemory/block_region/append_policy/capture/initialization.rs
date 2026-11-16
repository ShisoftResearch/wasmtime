//! Read-only owned initialization, followed by the existing preparation grant.
//! Ordinary/cold bootstrap and its unsealed discovery remain unchanged.
use super::*;
use crate::runtime::transaction::persist::control_initialization::CompleteControlInitializationFacts;

#[derive(Debug)]
pub(crate) struct InitializationReadObservation {
    observation: CaptureReadObservation,
}

impl InitializationReadObservation {
    pub(crate) fn validate(
        &self,
        initialization: &ControlInitializationExclusion,
        reader: &GcPageReader,
    ) -> Result<()> {
        self.observation
            .validate(initialization.read_only_barrier()?, reader)
    }
}

/// The embedded preparation owner performs the existing disable/release/live
/// pin cleanup on every error/drop. Its writer remains disabled until sealed
/// context facts and the actual runtime issuer attachment have both succeeded.
#[derive(Debug)]
pub(crate) struct ControlInitializationExclusion {
    preparation: PreparationExclusion,
    issuer_attached: bool,
}

impl ControlInitializationExclusion {
    pub(crate) fn acquire(
        ticket: PersistentGcCaptureSession,
        permit: &PersistentGcRegionPermit,
        reader: &GcPageReader,
    ) -> Result<Self> {
        ticket.validate()?;
        let runtime = ticket.runtime().clone();
        runtime.validate_capture_admission(permit)?;
        let owner = runtime.storage_execution_owner()?;
        // Claim/bind must have happened before capture: owner claim itself
        // requires native exclusion to be absent. No header discovery here.
        for region in 0..reader.region_count()? {
            reader.with_region_view(region, |view| {
                let source = view
                    .mapped_region_source()
                    .context("initialization requires mapped execution storage")?;
                owner.validate(&source.storage_coordination_key()?)
            })?;
        }
        let mut borrowed = CaptureBarrier::acquire(&runtime, permit, reader)?;
        borrowed
            .identity
            .members
            .set(
                borrowed
                    .participants
                    .iter()
                    .map(|p| p.pending_pin.clone())
                    .collect(),
            )
            .map_err(|_| crate::format_err!("initialization members already installed"))?;
        borrowed
            .identity
            .session
            .set(Arc::new(ticket))
            .map_err(|_| crate::format_err!("initialization session already installed"))?;
        let barrier = CaptureBarrier {
            participants: std::mem::take(&mut borrowed.participants),
            identity: borrowed.identity.clone(),
            runtime,
            _permit: None,
            armed: true,
            pending_recovery: None,
        };
        borrowed.armed = false;
        // Never call PreparationExclusion::acquire: that enables writers.
        Ok(Self {
            preparation: PreparationExclusion {
                barrier: Some(barrier),
            },
            issuer_attached: false,
        })
    }

    fn read_only_barrier(&self) -> Result<&CaptureBarrier<'static>> {
        let barrier = self
            .preparation
            .barrier
            .as_ref()
            .context("initialization exclusion was consumed")?;
        ensure!(
            !barrier.identity.writer_enabled.load(Ordering::Acquire)
                && !barrier.identity.releasing.load(Ordering::Acquire)
                && barrier
                    .participants
                    .iter()
                    .all(|p| !p.primary_bound.load(Ordering::Acquire)),
            "initialization is no longer read-only"
        );
        Ok(barrier)
    }

    pub(crate) fn validate(
        &self,
        permit: &PersistentGcRegionPermit,
        reader: &GcPageReader,
    ) -> Result<()> {
        let barrier = self.read_only_barrier()?;
        barrier.runtime.validate_capture_admission(permit)?;
        barrier.validate_read_only(reader)
    }

    pub(crate) fn observation(
        &self,
        reader: &GcPageReader,
    ) -> Result<InitializationReadObservation> {
        Ok(InitializationReadObservation {
            observation: self.read_only_barrier()?.read_observation(reader)?,
        })
    }

    pub(crate) fn validate_descriptor(
        &self,
        scope: crate::runtime::transaction::persist::gc_control::ControlScope,
        backing: &StorageCoordinationKey,
        slot: &Arc<AppendPolicySlot>,
        operation: &Arc<Mutex<()>>,
    ) -> Result<()> {
        let participant = self
            .read_only_barrier()?
            .participants
            .get(scope.region as usize)
            .context("initialization descriptor is outside capture cohort")?;
        ensure!(
            participant.scope == scope
                && &participant.slot.backing == backing
                && Arc::ptr_eq(&participant.slot, slot)
                && Arc::ptr_eq(&participant.operation, operation),
            "initialization descriptor differs from actual captured storage"
        );
        Ok(())
    }

    /// Only sealed whole-context facts can enter this transition. Storage
    /// mutexes are all released before taking the runtime admission/registry.
    pub(crate) fn attach_issuer(
        &mut self,
        facts: &CompleteControlInitializationFacts,
        reader: &GcPageReader,
    ) -> Result<()> {
        ensure!(
            !self.issuer_attached,
            "initialization issuer already attached"
        );
        facts.validate(self, reader)?;
        let barrier = self.read_only_barrier()?;
        let selected = facts.selection().selected();
        let selected_id = selected.map(|bundle| bundle.id());
        let selected_floor = selected.map(|bundle| bundle.birth_floor());
        ensure!(
            facts.selected_birth_floor() == selected_floor,
            "initialization selected floor differs from complete selection"
        );
        ensure!(
            facts.authority().len() == barrier.participants.len()
                && facts.selection().inventories().len() == barrier.participants.len(),
            "initialization lacks the complete positional cohort"
        );
        let floor = facts
            .next_stream_floor()
            .max(barrier.runtime.durable_stream_allocator_floor()?)
            .max(selected_floor.unwrap_or(0));
        let owner = barrier.runtime.storage_execution_owner()?;
        let participants = &barrier.participants;
        let cohort = participants
            .iter()
            .map(|p| (p.slot.backing.clone(), p.scope))
            .collect::<Vec<_>>();
        let mut order = (0..participants.len()).collect::<Vec<_>>();
        order.sort_by(|a, b| {
            participants[*a]
                .slot
                .backing
                .cmp(&participants[*b].slot.backing)
        });
        let operation_arcs = order
            .iter()
            .map(|i| participants[*i].operation.clone())
            .collect::<Vec<_>>();
        let issuer = {
            let _operations = operation_arcs
                .iter()
                .map(|operation| {
                    operation.lock().map_err(|_| {
                        crate::format_err!("initialization issuer operation lock poisoned")
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            let mut states = order
                .iter()
                .map(|i| participants[*i].slot.lock())
                .collect::<Result<Vec<_>>>()?;
            let natives = order
                .iter()
                .map(|i| participants[*i].slot.native.lock())
                .collect::<Result<Vec<_>>>()?;
            let existing = states.iter().find_map(|s| s.issuer.clone());
            for ((i, state), native) in order.iter().zip(&mut states).zip(&natives) {
                let p = &participants[*i];
                let inventory = &facts.selection().inventories()[*i];
                ensure!(
                    facts.authority()[*i] == (p.scope, p.revision)
                        && inventory.scope == p.scope
                        && state.scope == Some(p.scope)
                        && state.revision == p.revision,
                    "initialization authority or positional scope changed"
                );
                ensure!(
                    !state.recovery_required && state.active_writers == 0,
                    "initialization issuer requires nonquarantined idle slots"
                );
                ensure!(
                    native.active_total() == 0
                        && native.append_leases == 0
                        && native
                            .capture
                            .as_ref()
                            .is_some_and(|id| { Arc::ptr_eq(id, &barrier.identity) })
                        && !barrier.identity.writer_enabled.load(Ordering::Acquire),
                    "initialization issuer requires this exact read-only capture"
                );
                check_storage_execution_owner(&p.slot.backing, Some(&owner))?;
                if let Some(policy) = &state.policy {
                    ensure!(
                        policy.selected.contract().regions.len() == participants.len()
                            && policy
                                .selected
                                .contract()
                                .regions
                                .iter()
                                .zip(participants)
                                .all(|(scope, p)| *scope == p.scope),
                        "initialization issuer requires the whole selected cohort"
                    );
                } else if !state.unsealed_verified {
                    ensure!(
                        !state.authority_required,
                        "control headers require validated append policy; unsealed fallback rejected"
                    );
                    let control_headers =
                        [GC_CONTROL_STREAM, GC_CARRIER_STREAM]
                            .into_iter()
                            .any(|name| {
                                inventory.streams.get(&name).is_some_and(|stream| {
                                    !stream.logs.is_empty() || !stream.object_chunks.is_empty()
                                })
                            });
                    if control_headers {
                        // Preserve ordinary verify_unsealed's monotonic refusal
                        // latch, including after a failed complete initialization.
                        state.authority_required = true;
                        bail!(
                            "control headers require validated append policy; unsealed fallback rejected"
                        );
                    }
                }
                ensure!(
                    state.policy.as_ref().map(|policy| policy.selected.id()) == selected_id
                        && state.revision.batch == selected_id,
                    "initialization installed head differs from selected storage authority"
                );
                if let Some(existing) = &existing {
                    ensure!(
                        state
                            .issuer
                            .as_ref()
                            .is_some_and(|binding| Arc::ptr_eq(binding, existing))
                            && existing.cohort == cohort,
                        "initialization issuer cannot split an established cohort"
                    );
                }
            }
            if let Some(existing) = existing {
                existing.issuer.advance_floor(floor)?;
                existing.issuer.clone()
            } else {
                let issuer = Arc::new(crate::runtime::transaction::DurableStreamIssuer::new(floor));
                issuer.advance_floor(floor)?;
                let binding = Arc::new(SharedIssuerBinding {
                    cohort,
                    issuer: issuer.clone(),
                });
                // All fallible checks precede the first issuer installation.
                for (i, state) in order.iter().zip(&mut states) {
                    state.scope = Some(participants[*i].scope);
                    state.issuer = Some(binding.clone());
                }
                issuer
            }
        };
        // No operation, slot or native mutex is retained across this call.
        barrier.runtime.attach_durable_stream_issuer(
            issuer,
            participants.iter().map(|p| p.slot.clone()).collect(),
            selected_floor,
            facts.authority().to_vec(),
        )?;
        facts.validate(self, reader)?;
        self.issuer_attached = true;
        Ok(())
    }

    pub(crate) fn into_preparation(
        self,
        facts: &CompleteControlInitializationFacts,
        permit: &PersistentGcRegionPermit,
        reader: &GcPageReader,
    ) -> Result<PreparationExclusion> {
        ensure!(
            self.issuer_attached,
            "initialization issuer is not attached"
        );
        facts.validate(&self, reader)?;
        self.validate(permit, reader)?;
        self.read_only_barrier()?
            .identity
            .writer_enabled
            .store(true, Ordering::Release);
        // The same native identity stays installed; only its writer phase
        // changes. The caller binds actual primary backends before copying.
        Ok(self.preparation)
    }
}

#[cfg(all(test, unix))]
mod tests;
