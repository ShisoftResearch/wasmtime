//! Same-process adoption and exact replay of a registered pending publication.
//! No owner is inferred from an incarnation or path. Ordinary open stays blocked.
use super::*;
use crate::runtime::transaction::PreparedControlRuntimeAuthority;
use crate::runtime::vm::block_region::control_reservation::{
    ControlReservation, PendingControlRegistration, PendingNativeRegion, VerifiedControlPublication,
};

pub(crate) struct PendingRecoveryAdoption {
    identity: Arc<CaptureIdentity>,
    registration: Arc<PendingControlRegistration>,
    session: Arc<PersistentGcCaptureSession>,
}
impl core::fmt::Debug for PendingRecoveryAdoption {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PendingRecoveryAdoption")
            .field("regions", &self.registration.regions.len())
            .finish_non_exhaustive()
    }
}

pub(crate) fn lookup_pending_control_cohort(
    pins: Vec<Arc<StorageBackingPin>>,
) -> Result<Option<PendingRecoveryAdoption>> {
    ensure!(!pins.is_empty(), "pending lookup requires actual FD cohort");
    let mut keys = Vec::with_capacity(pins.len());
    let mut unique = BTreeSet::new();
    for pin in pins {
        pin.validate_key()?;
        ensure!(
            unique.insert(pin.key().clone()),
            "pending lookup repeats backing"
        );
        keys.push(pin.key().clone());
    }
    let Some(registry) = NATIVE.get() else {
        return Ok(None);
    };
    let found = {
        let registry = registry
            .lock()
            .map_err(|_| crate::format_err!("native exclusion registry poisoned"))?;
        keys.iter()
            .filter_map(|key| {
                registry
                    .get(key)
                    .and_then(|entry| entry.pending.as_ref())
                    .map(|pin| pin._native.clone())
            })
            .collect::<Vec<_>>()
    };
    let Some(native) = found.first() else {
        return Ok(None);
    };
    let identity = {
        let state = native.lock()?;
        let identity = state
            .capture
            .as_ref()
            .context("pending backing lost its capture identity")?;
        ensure!(
            identity.pending.load(Ordering::Acquire)
                && state.active_total() == 0
                && state.append_leases == 0,
            "pending backing is not idle quarantine"
        );
        identity.clone()
    };
    let registration = identity
        .registration
        .get()
        .context("quarantined mutation has no registered publication plan")?
        .clone();
    ensure!(
        keys.len() == registration.regions.len()
            && keys
                .iter()
                .zip(&registration.regions)
                .all(|(key, r)| *key == r.backing),
        "pending lookup must match exact ordered registered FD cohort"
    );
    for baseline in &registration.regions {
        let slot = AppendPolicySlot::shared(
            baseline.backing.clone(),
            StorageIncarnation {
                high: baseline.scope.incarnation_high,
                low: baseline.scope.incarnation_low,
            },
        )?;
        let state = slot.native.lock()?;
        ensure!(
            state.active_total() == 0
                && state.append_leases == 0
                && state
                    .capture
                    .as_ref()
                    .is_some_and(|id| Arc::ptr_eq(id, &identity)),
            "pending lookup cohort has in-flight access or a different identity"
        );
    }
    ensure!(
        identity.live.load(Ordering::Acquire) == 0 && !identity.recovering.load(Ordering::Acquire),
        "pending publication has live native capabilities or recovery"
    );
    let session = identity
        .session
        .get()
        .context("pending publication has no owned runtime session")?
        .clone();
    Ok(Some(PendingRecoveryAdoption {
        identity,
        registration,
        session,
    }))
}
impl PendingRecoveryAdoption {
    pub(crate) fn runtime(&self) -> &TransactionRegionRuntime {
        self.session.runtime()
    }
    pub(crate) fn session(&self) -> &PersistentGcCaptureSession {
        &self.session
    }
    pub(crate) fn reader(&self) -> &GcPageReader {
        &self.registration.reader
    }

    pub(crate) fn resume(
        &self,
        permit: &PersistentGcRegionPermit,
    ) -> Result<PendingControlRecovery> {
        self.runtime().validate_capture_admission(permit)?;
        self.session.validate()?;
        ensure!(
            self.identity.pending.load(Ordering::Acquire),
            "pending publication already resolved"
        );
        let mut slots = Vec::with_capacity(self.registration.regions.len());
        let mut operations = Vec::with_capacity(self.registration.regions.len());
        for r in &self.registration.regions {
            let slot = AppendPolicySlot::shared(
                r.backing.clone(),
                StorageIncarnation {
                    high: r.scope.incarnation_high,
                    low: r.scope.incarnation_low,
                },
            )?;
            operations.push((r.backing.clone(), slot.native.operation_lock()?));
            slots.push(slot);
        }
        operations.sort_by(|a, b| a.0.cmp(&b.0));
        let operation_guards = operations
            .iter()
            .map(|(_, op)| {
                op.try_lock()
                    .map_err(|_| crate::format_err!("pending backing operation is busy"))
            })
            .collect::<Result<Vec<_>>>()?;
        let slot_guards = slots
            .iter()
            .map(|slot| slot.lock())
            .collect::<Result<Vec<_>>>()?;
        let native_guards = slots
            .iter()
            .map(|slot| slot.native.lock())
            .collect::<Result<Vec<_>>>()?;
        for ((r, slot), native) in self
            .registration
            .regions
            .iter()
            .zip(&slot_guards)
            .zip(&native_guards)
        {
            ensure!(
                slot.revision == r.revision
                    && !slot.recovery_required
                    && slot.active_writers == 0
                    && native.active_total() == 0
                    && native.append_leases == 0
                    && native
                        .capture
                        .as_ref()
                        .is_some_and(|id| Arc::ptr_eq(id, &self.identity)),
                "pending cohort has in-flight access or changed identity/revision"
            );
        }
        ensure!(
            self.identity.live.load(Ordering::Acquire) == 0,
            "pending native capabilities still live"
        );
        self.identity
            .recovering
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| crate::format_err!("pending recovery already active"))?;
        let claim = PendingRecoveryClaim(self.identity.clone());
        drop(native_guards);
        drop(slot_guards);
        drop(operation_guards);
        self.registration.validate_span_preimages()?;
        let hint = self.registration.cursor_hint();
        let mut extent_order = Vec::new();
        for (&region, plan) in &self.registration.cohort.regions {
            extent_order.extend(plan.successors.iter().map(|index| (region, *index)));
        }
        for (&region, plan) in &self.registration.cohort.regions {
            extent_order
                .extend((plan.successors.len()..plan.claims.len()).map(|index| (region, index)));
        }
        ensure!(
            hint.next_extent <= extent_order.len()
                && hint.next_record <= self.registration.cohort.publication.records().len()
                && (hint.next_record == 0 || hint.next_extent == extent_order.len()),
            "pending cursor hint outside immutable plan"
        );
        let owner = self.runtime().storage_execution_owner()?;
        let mut participants = Vec::with_capacity(self.registration.regions.len());
        let mut regions = Vec::with_capacity(self.registration.regions.len());
        for baseline in &self.registration.regions {
            let mut native = baseline.transport.reconstruct_read_only(
                &baseline.backing,
                baseline.scope,
                owner.clone(),
            )?;
            let plan = &self.registration.cohort.regions[&baseline.scope.region];
            let completed = extent_order[..hint.next_extent]
                .iter()
                .filter(|(r, _)| *r == baseline.scope.region)
                .map(|(_, index)| *index)
                .collect::<Vec<_>>();
            native.restore_allocator_snapshot(plan, &completed, baseline.revision)?;
            let view = native.view();
            let slot = AppendPolicySlot::shared(
                baseline.backing.clone(),
                StorageIncarnation {
                    high: baseline.scope.incarnation_high,
                    low: baseline.scope.incarnation_low,
                },
            )?;
            let operation = slot.native.operation_lock()?;
            let source = view
                .mapped_region_source()
                .context("pending native lost actual mapping")?;
            let pending_pin = Arc::new(PendingBacking {
                _native: slot.native.clone(),
                _source: source,
            });
            participants.push(Participant {
                scope: baseline.scope,
                revision: baseline.revision,
                slot,
                operation,
                block_size: view.block_size(),
                blocks: view.num_blocks(),
                pending_pin,
                primary_bound: AtomicBool::new(true),
            });
            regions.push(native);
        }
        let barrier = CaptureBarrier {
            participants,
            identity: self.identity.clone(),
            runtime: self.runtime().clone(),
            _permit: None,
            armed: true,
            pending_recovery: Some(self.registration.clone()),
        };
        barrier.validate_reader(&self.registration.reader)?;
        let total = self.registration.cohort.publication.records().len();
        // No fabricated append receipt: replay the exact final record if all
        // prior acknowledgments had completed before the owner's handle drop.
        let fully_written = hint.next_extent == extent_order.len() && hint.next_record == total;
        let next_record = if fully_written {
            total.checked_sub(1).context("pending plan lacks seal")?
        } else {
            hint.next_record
        };
        let reservation = ControlReservation {
            barrier,
            reader: self.registration.reader.clone(),
            cohort: self.registration.cohort.clone(),
            extent_order,
            next_extent: hint.next_extent,
            next_record,
            failed: hint.in_flight || fully_written,
            last_receipt: None,
            seal_stabilized: false,
        };
        Ok(PendingControlRecovery {
            runtime: self.runtime().clone(),
            reservation: Some(reservation),
            verified: None,
            regions,
            installed: None,
            _claim: claim,
        })
    }
}

struct PendingRecoveryClaim(Arc<CaptureIdentity>);
impl Drop for PendingRecoveryClaim {
    fn drop(&mut self) {
        self.0.recovering.store(false, Ordering::Release);
    }
}

pub(crate) struct PendingControlRecovery {
    runtime: TransactionRegionRuntime,
    reservation: Option<ControlReservation<'static>>,
    verified: Option<VerifiedControlPublication<'static>>,
    regions: Vec<PendingNativeRegion>,
    installed: Option<Arc<ValidatedControlBundle>>,
    _claim: PendingRecoveryClaim,
}
impl PendingControlRecovery {
    /// At most `steps` reserved extents/records, each using exact idempotent I/O.
    pub(crate) fn run_steps(
        &mut self,
        permit: &PersistentGcRegionPermit,
        steps: usize,
    ) -> Result<bool> {
        self.runtime.validate_capture_admission(permit)?;
        ensure!(steps > 0, "pending recovery requires positive step budget");
        if self.verified.is_some() || self.installed.is_some() {
            return Ok(true);
        }
        let reservation = self
            .reservation
            .as_mut()
            .context("pending recovery lost reservation")?;
        for _ in 0..steps {
            let scope = reservation
                .next_extent()
                .map(|(scope, _)| scope)
                .or_else(|| reservation.next_record_scope());
            let Some(scope) = scope else {
                return Ok(true);
            };
            let writer = self
                .regions
                .get_mut(scope.region as usize)
                .context("pending writer region missing")?
                .writer();
            if reservation.failed {
                reservation.retry_current_step(writer)?;
            } else if reservation.next_extent().is_some() {
                reservation.initialize_next_extent(writer)?;
            } else {
                reservation.append_next_record(writer)?;
            }
        }
        Ok(reservation.next_extent().is_none() && reservation.next_record_scope().is_none())
    }
    pub(crate) fn verify(&mut self, permit: &PersistentGcRegionPermit) -> Result<()> {
        self.runtime.validate_capture_admission(permit)?;
        if self.verified.is_some() || self.installed.is_some() {
            return Ok(());
        }
        let reservation = self
            .reservation
            .as_mut()
            .context("pending recovery lost reservation")?;
        ensure!(
            reservation.next_extent().is_none() && reservation.next_record_scope().is_none(),
            "pending plan not fully replayed"
        );
        let publisher = reservation.publication().id().scope.region;
        reservation.stabilize_final_seal(self.regions[publisher as usize].writer())?;
        self.verified = Some(ControlReservation::verify_finish(&mut self.reservation)?);
        Ok(())
    }
    pub(crate) fn install_noop(&mut self, permit: &PersistentGcRegionPermit) -> Result<()> {
        self.runtime.validate_capture_admission(permit)?;
        if self.installed.is_some() {
            return Ok(());
        }
        let selected = self
            .verified
            .as_ref()
            .context("pending publication not verified")?
            .selected
            .clone();
        let writers = self
            .regions
            .iter_mut()
            .map(PendingNativeRegion::writer)
            .collect();
        let mut prepared = Some(VerifiedControlPublication::prepare_install(
            &mut self.verified,
            writers,
        )?);
        let outcome = (|| {
            let native = prepared.as_ref().unwrap();
            let runtime: PreparedControlRuntimeAuthority =
                self.runtime.prepare_control_runtime_authority(
                    native.session()?,
                    native.selected(),
                    native.projected_revisions().to_vec(),
                )?;
            PreparedControlInstall::commit_with_runtime(&mut prepared, runtime, || {})
        })();
        if outcome.is_err() {
            if let Some(prepared) = prepared.take() {
                self.verified = Some(prepared.into_verified());
            }
        } else {
            self.installed = Some(selected);
        }
        outcome
    }
    /// Only after normal atomic installation. Drop this recovery and the adoption
    /// handle before clearing Runtime pending; those own the real session.
    pub(crate) fn take_installed_regions(&mut self) -> Result<Vec<PendingNativeRegion>> {
        ensure!(
            self.installed.is_some(),
            "pending native regions are not installed"
        );
        Ok(std::mem::take(&mut self.regions))
    }
    pub(crate) fn installed_selected(&self) -> Option<&Arc<ValidatedControlBundle>> {
        self.installed.as_ref()
    }
}

#[cfg(test)]
mod tests;
