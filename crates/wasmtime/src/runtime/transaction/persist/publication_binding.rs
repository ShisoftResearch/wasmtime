//! A publication fixes its destination and holds admission before any durable
//! effect. This capability is not commit or recovery authority.
use super::gc_control::ControlScope;
use super::*;
use crate::runtime::transaction::region_runtime::{
    DurableLogSegment, PersistentGcCaptureSession, PersistentGcRegionPermit,
    TransactionRegionRuntime, UserTransactionRegionPermit,
};
use crate::runtime::vm::block_region::{
    AppendPolicySlot, ControlInitializationExclusion, ControlPhysicalInventory,
    MappedGcReadBackend, OwnedAppendLease,
};

pub(super) fn next_instance() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .expect("publication backend instance exhausted")
}

/// Metadata-only bootstrap inputs retain the canonical slot and the existing
/// operation mutex. The read mapping is used only while every cohort operation
/// lock is held; no object body is loaded by this path.
#[derive(Debug)]
pub(crate) struct PublicationBootstrapRegion {
    scope: ControlScope,
    backing: StorageCoordinationKey,
    slot: Arc<AppendPolicySlot>,
    operation: Arc<Mutex<()>>,
    mapped: MappedGcReadBackend,
}

impl PublicationBootstrapRegion {
    pub(super) fn scope(&self) -> ControlScope {
        self.scope
    }
    pub(super) fn coordinator_slot(&self) -> &Arc<AppendPolicySlot> {
        &self.slot
    }
    pub(crate) fn backing_key(&self) -> &StorageCoordinationKey {
        &self.backing
    }
    pub(crate) fn operation_lock(&self) -> Arc<Mutex<()>> {
        self.operation.clone()
    }
}

/// Raw positional descriptors and the continuously closed read-only capture.
/// No inventory, stream history, append lease, or writer grant is built here.
#[derive(Debug)]
pub(crate) struct RawControlInitializationParts {
    pub(crate) reader: GcPageReader,
    pub(crate) regions: Vec<PublicationBootstrapRegion>,
    pub(crate) exclusion: ControlInitializationExclusion,
}

impl TxDurableLog {
    pub(crate) fn begin_control_initialization_parts(
        &mut self,
        permit: &PersistentGcRegionPermit,
        session: PersistentGcCaptureSession,
    ) -> Result<RawControlInitializationParts> {
        session.validate()?;
        let runtime = session.runtime();
        runtime.validate_capture_admission(permit)?;
        let regions = self.storage.control_initialization_regions()?;
        ensure!(
            !regions.is_empty(),
            "control initialization requires physical regions"
        );
        let owner = runtime.storage_execution_owner()?;
        for region in &regions {
            crate::runtime::vm::block_region::check_storage_execution_owner(
                &region.backing,
                Some(&owner),
            )?;
        }
        let pins = regions
            .iter()
            .map(|region| {
                BlockRegionBackendView::new(&region.mapped)
                    .mapped_region_source()
                    .context("initialization lacks mapped execution backing")?
                    .backing_lifetime_pin()
            })
            .collect::<Result<Vec<_>>>()?;
        // Ownership claim itself refuses a captured backing. Keep established
        // runtime ownership on all later errors, just like ordinary bootstrap.
        owner.claim(pins)?;
        self.storage.bind_execution_owner(owner)?;
        let reader = self.gc_page_reader()?;
        let exclusion = ControlInitializationExclusion::acquire(session, permit, &reader)?;
        for region in &regions {
            exclusion.validate_descriptor(
                region.scope,
                &region.backing,
                &region.slot,
                &region.operation,
            )?;
            reader.with_region_view(region.scope.region, |view| {
                let described = BlockRegionBackendView::new(&region.mapped);
                ensure!(
                    view.block_size() == described.block_size()
                        && view.num_blocks() == described.num_blocks(),
                    "initialization descriptor geometry changed before capture"
                );
                Ok(())
            })?;
        }
        Ok(RawControlInitializationParts {
            reader,
            regions,
            exclusion,
        })
    }

    /// Reconcile observed headers, selected floors, and process-local unused
    /// issuance BEFORE first user admission. Every call revalidates the full
    /// cohort/revision; another runtime alias cannot create a private namespace.
    pub(crate) fn bootstrap_publication_allocator(
        &self,
        runtime: &TransactionRegionRuntime,
    ) -> Result<()> {
        let regions = self.storage.publication_bootstrap_regions()?;
        if regions.is_empty() {
            ensure!(
                self.storage.publication_is_volatile(),
                "durable allocator bootstrap requires physical regions"
            );
            return Ok(());
        }
        let execution_owner = runtime.storage_execution_owner()?;
        // Per transaction: once this owner holds every region, skip the
        // registry checks and the re-claim (which duplicates and stats every
        // backing's descriptor and takes the process-wide owner registry).
        let keys = regions
            .iter()
            .map(|region| region.backing.clone())
            .collect::<Vec<_>>();
        let owned = execution_owner.owns_all(&keys)?;
        if !owned {
            for region in &regions {
                crate::runtime::vm::block_region::check_storage_execution_owner(
                    &region.backing,
                    Some(&execution_owner),
                )?;
            }
        }
        if runtime.has_attached_stores()? && owned {
            self.storage.bind_execution_owner(execution_owner)?;
        } else if runtime.has_attached_stores()? {
            let pins = regions
                .iter()
                .map(|region| {
                    BlockRegionBackendView::new(&region.mapped)
                        .mapped_region_source()
                        .context("execution bootstrap lacks mapped storage")?
                        .backing_lifetime_pin()
                })
                .collect::<Result<Vec<_>>>()?;
            execution_owner.claim(pins)?;
            self.storage.bind_execution_owner(execution_owner)?;
        }
        let current = publication_bootstrap_is_current(runtime, &regions)?;
        #[cfg(test)]
        bootstrap_counter::record(current);
        // Test builds bootstrap anyway (unless a timing test turned the
        // cross-checks off) and check that skipping was harmless.
        #[cfg(test)]
        let check = crate::runtime::vm::block_region::image_refresh_counter::check_skips();
        #[cfg(not(test))]
        let check = false;
        if current && !check {
            return Ok(());
        }
        // Reader construction takes per-region operation locks; do this before
        // acquiring the complete cohort lock set below.
        let reader = self.gc_page_reader()?;
        bootstrap_region_metadata_checking_skip(runtime, regions, reader, current)
    }
}

/// A publication bootstrap scans every region's control inventory to derive
/// the stream issuer's floor and validate selected control authority. Once the
/// issuer is attached for this cohort, application streams are issued only by
/// that shared issuer, so a repeated scan finds nothing above its floor. Skip
/// it while every region keeps the revision (and so the installed selected
/// control authority, if any) the issuer was attached under.
///
/// With selected authority installed (every persistent GC cycle installs one,
/// and it stays for the region's lifetime), the full path also re-reads the
/// selected seal and re-validates the physical inventory against it. That
/// confirms what an unchanged revision already implies. A seal is written
/// only inside a control capture, which excludes every native mutation of its
/// cohort (`check_unclaimed`) until the installation swap bumps every region's
/// revision, and so fails the comparison below; a capture that stops after
/// its preparation began stays pending and keeps the exclusion. Every append
/// between installations is checked against the installed policy itself
/// (`policy_before_append`, `policy_before_lp`), and no other process can
/// store to a backing this runtime's execution owner holds. Requiring no
/// policy here made every commit after the first GC rescan the region twice
/// (about 3 ms each on Optane,
/// `docs/shisoft/2026-11-28-gc-after-commit-slowdown.md`). Test builds still
/// rescan behind every skip and check floor and authority.
fn publication_bootstrap_is_current(
    runtime: &TransactionRegionRuntime,
    regions: &[PublicationBootstrapRegion],
) -> Result<bool> {
    let mut authority = Vec::with_capacity(regions.len());
    let mut selected = None;
    for (index, region) in regions.iter().enumerate() {
        if region.scope.region as usize != index {
            return Ok(false);
        }
        // Policy first, then revision: an installation in between leaves a
        // revision whose batch differs from the policy read, never a match.
        let policy = region.slot.policy()?;
        let revision = region.slot.revision()?;
        let id = policy.as_ref().map(|policy| policy.selected().id());
        if revision.batch != id || (index > 0 && selected.map(|(id, _)| id) != Some(id)) {
            return Ok(false);
        }
        if index == 0 {
            selected = Some((
                id,
                policy.as_ref().map(|policy| policy.selected().birth_floor()),
            ));
        }
        authority.push((region.scope, revision));
    }
    let Some((_, selected_floor)) = selected else {
        return Ok(false);
    };
    let slots = regions.iter().map(|r| r.slot.clone()).collect::<Vec<_>>();
    runtime.durable_stream_issuer_is_current(&slots, selected_floor, &authority)
}

/// Test-only count of this thread's publication bootstraps: those a
/// production build runs as a full region scan (not current) and those it
/// skips (`publication_bootstrap_is_current`).
#[cfg(test)]
pub(crate) mod bootstrap_counter {
    use core::cell::Cell;
    std::thread_local! {
        static FULL: Cell<u64> = const { Cell::new(0) };
        static SKIPPED: Cell<u64> = const { Cell::new(0) };
    }
    pub(super) fn record(current: bool) {
        if current {
            SKIPPED.with(|c| c.set(c.get() + 1));
        } else {
            FULL.with(|c| c.set(c.get() + 1));
        }
    }
    /// (full, skipped) bootstraps on this thread since the last call.
    pub(crate) fn take() -> (u64, u64) {
        (FULL.with(|c| c.replace(0)), SKIPPED.with(|c| c.replace(0)))
    }
}

/// Metadata admission shared by ordinary bootstrap and execution reopen. Call
/// before decoding/materializing a recovered cohort, with its actual owner held.
pub(super) fn bootstrap_region_metadata(
    runtime: &TransactionRegionRuntime,
    regions: Vec<PublicationBootstrapRegion>,
    reader: GcPageReader,
) -> Result<()> {
    bootstrap_region_metadata_checking_skip(runtime, regions, reader, false)
}

/// `skippable`: the caller found the bootstrap current (test builds still run
/// it). Then every application stream the scan observes must already be below
/// the shared issuer's floor, which the issuer raises past every stream it
/// issues; one above it would be a stream a skipped scan missed.
fn bootstrap_region_metadata_checking_skip(
    runtime: &TransactionRegionRuntime,
    regions: Vec<PublicationBootstrapRegion>,
    reader: GcPageReader,
    skippable: bool,
) -> Result<()> {
    let _ = skippable;
    let mut observed_floor = 0u32;
    let mut floor = runtime.durable_stream_allocator_floor()?;
    let scopes = regions.iter().map(|r| r.scope).collect::<Vec<_>>();
    let mut ordered = regions.iter().collect::<Vec<_>>();
    ordered.sort_by(|a, b| a.backing.cmp(&b.backing));
    for pair in ordered.windows(2) {
        ensure!(
            pair[0].backing != pair[1].backing
                && !Arc::ptr_eq(&pair[0].operation, &pair[1].operation),
            "publication cohort repeats a physical backing or operation mutex"
        );
    }
    // Also reject a reused preferred mutex on nonadjacent backing keys,
    // before locking any participant (otherwise that would self-deadlock).
    for (index, a) in ordered.iter().enumerate() {
        ensure!(
            ordered[..index]
                .iter()
                .all(|b| !Arc::ptr_eq(&a.operation, &b.operation)),
            "publication cohort repeats an operation mutex"
        );
    }
    let (issuer, selected_floor, authority) = {
        let _operations = ordered
            .iter()
            .map(|r| {
                r.operation.lock().map_err(|_| {
                    crate::format_err!("publication bootstrap operation lock poisoned")
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let policies = regions
            .iter()
            .map(|r| r.slot.policy())
            .collect::<Result<Vec<_>>>()?;
        let selected_id = policies[0].as_ref().map(|p| p.selected().id());
        if let Some(policy) = &policies[0] {
            ensure!(
                policy.selected().contract().regions == scopes,
                "publication binding does not guard the complete selected storage cohort"
            );
        }
        let current_selected = match selected_id {
            Some(id) => {
                let selected =
                    crate::runtime::vm::block_region::ValidatedControlBundle::read_selected(
                        &reader,
                        id.scope.region,
                    )?
                    .context("installed control authority is missing from current storage")?;
                ensure!(
                    selected.id() == id,
                    "installed control authority is not the current selected seal"
                );
                Some(selected)
            }
            None => None,
        };
        let selected_floor = current_selected
            .as_ref()
            .map(|selected| selected.birth_floor());
        let mut authority = Vec::with_capacity(regions.len());
        for (index, (region, policy)) in regions.iter().zip(&policies).enumerate() {
            ensure!(
                region.scope.region as usize == index,
                "publication bootstrap region order differs from scope"
            );
            ensure!(
                policy.as_ref().map(|p| p.selected().id()) == selected_id,
                "publication bootstrap has inconsistent selected authority"
            );
            let view = BlockRegionBackendView::new(&region.mapped);
            let inventory = ControlPhysicalInventory::scan(&view, region.scope.region)?;
            ensure!(
                inventory.scope == region.scope,
                "publication bootstrap storage incarnation changed"
            );
            if let Some(selected) = &current_selected {
                ensure!(
                    selected.contract().regions == scopes,
                    "publication bootstrap must include the full selected cohort"
                );
                selected.validate_inventory(&view, &inventory)?;
            }
            let revision = region.slot.revision()?;
            ensure!(
                revision.batch == selected_id,
                "publication bootstrap policy revision changed"
            );
            authority.push((region.scope, revision));
            for &stream in inventory.streams.keys() {
                if crate::runtime::vm::block_region::is_application_log_stream(stream) {
                    let above = stream
                        .checked_add(1)
                        .context("observed ordinary stream high-water overflow")?;
                    floor = floor.max(above);
                    observed_floor = observed_floor.max(above);
                }
            }
        }
        #[cfg(test)]
        if skippable {
            let issuer_next = regions[0]
                .slot
                .shared_issuer_next()?
                .context("skippable publication bootstrap without a shared issuer")?;
            ensure!(
                observed_floor <= issuer_next,
                "skipped publication bootstrap would have missed stream floor \
                 {observed_floor} (issuer at {issuer_next})"
            );
            // The rescan re-read the selected seal from storage: a skip is
            // harmless only if it is the authority the issuer is attached
            // under, with the same birth floor.
            runtime
                .validate_durable_stream_authority(selected_floor, &authority)
                .context("skipped publication bootstrap would have kept stale selected authority")?;
        }
        let _ = observed_floor;
        floor = floor.max(selected_floor.unwrap_or(0));
        let participants = regions
            .iter()
            .map(|r| (r.slot.clone(), r.scope))
            .collect::<Vec<_>>();
        let issuer = AppendPolicySlot::share_stream_issuer(&participants, floor)?;
        (issuer, selected_floor, authority)
    };
    // The owning runtime interlock is acquired without storage mutexes held.
    // A later policy revision cannot sneak into a publication: target
    // preparation obtains fresh owned leases, and binding checks its floor.
    let slots = regions.iter().map(|region| region.slot.clone()).collect();
    runtime.attach_durable_stream_issuer(issuer, slots, selected_floor, authority)
}

#[derive(Debug)]
pub(crate) struct PreparedRegions {
    pub(in crate::runtime::transaction) selected: u32,
    pub(in crate::runtime::transaction) leases: Vec<OwnedAppendLease>,
}
impl PreparedRegions {
    pub(super) fn volatile() -> Self {
        Self {
            selected: 0,
            leases: Vec::new(),
        }
    }
    fn validate_allocator(&self, runtime: &TransactionRegionRuntime) -> Result<()> {
        if self.leases.is_empty() {
            return Ok(());
        }
        let authority = self
            .leases
            .iter()
            .map(|lease| (lease.scope(), lease.revision()))
            .collect::<Vec<_>>();
        let selected = self.leases[0].selected().map(|bundle| bundle.birth_floor());
        runtime.validate_durable_stream_authority(selected, &authority)
    }

    fn validate(&self) -> Result<()> {
        if self.leases.is_empty() {
            ensure!(
                self.selected == 0,
                "invalid volatile publication destination"
            );
            return Ok(());
        }
        ensure!(
            (self.selected as usize) < self.leases.len(),
            "publication destination is missing"
        );
        let selected = self.leases[0].selected().map(|bundle| bundle.id());
        if let Some(bundle) = self.leases[0].selected() {
            ensure!(
                bundle.contract().regions.len() == self.leases.len()
                    && bundle
                        .contract()
                        .regions
                        .iter()
                        .zip(&self.leases)
                        .all(|(scope, lease)| *scope == lease.scope()),
                "publication binding does not guard the complete selected storage cohort"
            );
        }
        for (region, lease) in self.leases.iter().enumerate() {
            lease.validate()?;
            ensure!(
                lease.scope().region as usize == region,
                "publication cohort region mismatch"
            );
            ensure!(
                lease.selected().map(|bundle| bundle.id()) == selected,
                "publication cohort has inconsistent selected control authority"
            );
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct PreparedTarget {
    instance: u64,
    runtime: TransactionRegionRuntime,
    permit: UserTransactionRegionPermit,
    regions: PreparedRegions,
}

impl PreparedTarget {
    /// The user permit this target holds until publication ends.
    pub(crate) fn permit(&self) -> &UserTransactionRegionPermit {
        &self.permit
    }
}

#[derive(Debug)]
pub(crate) struct BoundPublication {
    instance: u64,
    stream: u32,
    txid: u32,
    regions: PreparedRegions,
    // Keep admission alive through suspended workspaces and terminal handling.
    _permit: Option<UserTransactionRegionPermit>,
}
impl PreparedTarget {
    pub(crate) fn bind(
        self,
        runtime: &TransactionRegionRuntime,
        segment: DurableLogSegment,
        txid: u32,
    ) -> Result<(DurableLogSegment, Arc<BoundPublication>)> {
        ensure!(
            self.runtime.is_shared_with(runtime),
            "publication target runtime mismatch"
        );
        ensure!(
            txid <= u32::MAX >> 1,
            "publication transaction ID exceeds LP encoding"
        );
        self.regions.validate()?;
        let owner = runtime.storage_execution_owner()?;
        for lease in &self.regions.leases {
            lease.validate_execution_owner(&owner)?;
        }
        self.regions.validate_allocator(runtime)?;
        // Every fallible admission/identity check precedes the failure-atomic
        // allocator rebind. Afterwards token assembly cannot return an error.
        let segment = if let Some(lease) = self.regions.leases.get(self.regions.selected as usize) {
            match lease.selected() {
                Some(selected) => runtime
                    .bind_log_segment_for_permit(segment, lease.scope(), selected, &self.permit)?
                    .segment(),
                None => runtime.bind_unsealed_log_segment_for_permit(
                    segment,
                    lease.scope(),
                    &self.permit,
                )?,
            }
        } else {
            segment
        };
        Ok((
            segment,
            Arc::new(BoundPublication {
                instance: self.instance,
                stream: segment.stream_id(),
                txid,
                regions: self.regions,
                _permit: Some(self.permit),
            }),
        ))
    }
}
impl BoundPublication {
    pub(crate) fn stream_id(&self) -> u32 {
        self.stream
    }
    pub(crate) fn txid(&self) -> u32 {
        self.txid
    }
    #[cfg(test)]
    pub(crate) fn scope(&self) -> Option<ControlScope> {
        self.regions
            .leases
            .get(self.regions.selected as usize)
            .map(|lease| lease.scope())
    }
    pub(crate) fn mark_recovery_required(&self) -> Result<()> {
        let mut first_error = None;
        for lease in &self.regions.leases {
            if let Err(error) = lease.mark_recovery_required() {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        #[cfg(feature = "transaction-address-offset")]
        if let Some(permit) = &self._permit {
            if let Err(error) = permit.quarantine_publication_waiters() {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
    pub(super) fn validate(&self, log: &TxDurableLog) -> Result<()> {
        ensure!(
            self.instance == log.publication_instance,
            "publication binding belongs to another backend instance"
        );
        self.regions.validate()?;
        if self.regions.leases.is_empty() {
            ensure!(
                log.storage.publication_is_volatile(),
                "durable publication requires storage admission"
            );
        } else {
            for lease in &self.regions.leases {
                let scope = lease.scope();
                let actual = log.storage.gc_storage_incarnation(scope.region)?;
                ensure!(
                    actual.high == scope.incarnation_high && actual.low == scope.incarnation_low,
                    "publication storage incarnation changed"
                );
            }
        }
        Ok(())
    }
}
impl TxDurableLog {
    pub(crate) fn publication_observation(&self) -> (u64, u64) {
        (
            self.publication_instance,
            self.publication_revision.load(Ordering::Acquire),
        )
    }

    pub(crate) fn prepare_publication_target(
        &self,
        runtime: &TransactionRegionRuntime,
    ) -> Result<PreparedTarget> {
        self.publication_revision
            .try_update(Ordering::AcqRel, Ordering::Acquire, |revision| {
                revision.checked_add(1)
            })
            .map_err(|_| crate::format_err!("publication revision exhausted"))?;
        self.bootstrap_publication_allocator(runtime)?;
        let permit = runtime.begin_user_transaction_region()?;
        let regions = self.storage.prepare_publication_regions()?;
        regions.validate()?;
        ensure!(
            !regions.leases.is_empty() || self.storage.publication_is_volatile(),
            "durable publication requires storage admission"
        );
        Ok(PreparedTarget {
            instance: self.publication_instance,
            runtime: runtime.clone(),
            permit,
            regions,
        })
    }
    pub(crate) fn prepare_volatile_publication(
        &self,
        stream: u32,
        txid: u32,
    ) -> Result<Arc<BoundPublication>> {
        ensure!(
            self.storage.publication_is_volatile(),
            "durable publication requires a shared region runtime"
        );
        ensure!(
            txid <= u32::MAX >> 1,
            "publication transaction ID exceeds LP encoding"
        );
        Ok(Arc::new(BoundPublication {
            instance: self.publication_instance,
            stream,
            txid,
            regions: PreparedRegions::volatile(),
            _permit: None,
        }))
    }
    pub(crate) fn bound_stream_sink(
        &mut self,
        binding: &Arc<BoundPublication>,
    ) -> Result<TxDurableLogSink<'_>> {
        binding.validate(self)?;
        Ok(TxDurableLogSink {
            stream_id: binding.stream,
            log: self,
            binding: Some(binding.clone()),
        })
    }
    pub(crate) fn ensure_type_layout_for(
        &mut self,
        binding: &BoundPublication,
        layout: &PersistentTypeLayout,
    ) -> Result<()> {
        // Every participant is held by the binding before the first fanout write.
        binding.validate(self)?;
        self.storage.ensure_type_layout(layout)
    }
}
impl TxDurableLogSink<'_> {
    pub(super) fn publication_region(&self) -> u32 {
        self.binding
            .as_ref()
            .map_or(0, |binding| binding.regions.selected)
    }
    pub(super) fn publication_backend(&mut self) -> Result<&mut dyn TxDurableLogBackend> {
        if let Some(binding) = self.binding.as_ref() {
            binding.validate(self.log)?;
            self.log
                .storage
                .publication_backend(binding.regions.selected)
        } else {
            Ok(self.log.storage.as_mut())
        }
    }
}

impl<R: DurableRegionStorage> DurableRegionLog<R> {
    pub(in crate::runtime::transaction) fn publication_bootstrap_region(
        &self,
        region: u32,
    ) -> Result<PublicationBootstrapRegion> {
        // Per transaction: a descriptor of fixed identities, no block
        // metadata, so no storage lock.
        self.with_commit_handle_ref(|this| {
            Ok(PublicationBootstrapRegion {
                scope: ControlScope {
                    incarnation_high: this.storage_incarnation.high,
                    incarnation_low: this.storage_incarnation.low,
                    region,
                },
                backing: this.region.storage_coordination_key()?,
                slot: this.region.append_policy_slot()?,
                operation: this
                    .shared_allocator_lock
                    .clone()
                    .context("durable bootstrap requires its canonical operation mutex")?,
                mapped: MappedGcReadBackend::from_view(&this.region.view())?,
            })
        })
    }

    pub(in crate::runtime::transaction) fn control_initialization_region(
        &self,
        region: u32,
    ) -> Result<PublicationBootstrapRegion> {
        self.with_shared_storage_lock_ref(|this| {
            let view = this.region.view();
            let incarnation = view.storage_incarnation()?;
            ensure!(
                incarnation == this.storage_incarnation,
                "initialization descriptor storage incarnation changed"
            );
            Ok(PublicationBootstrapRegion {
                scope: ControlScope {
                    incarnation_high: incarnation.high,
                    incarnation_low: incarnation.low,
                    region,
                },
                backing: this.region.storage_coordination_key()?,
                slot: this.region.control_initialization_slot()?,
                operation: this
                    .shared_allocator_lock
                    .clone()
                    .context("initialization requires its canonical operation mutex")?,
                mapped: MappedGcReadBackend::from_view(&view)?,
            })
        })
    }

    pub(in crate::runtime::transaction) fn acquire_publication_lease(
        &self,
        region: u32,
    ) -> Result<OwnedAppendLease> {
        // Per transaction. The lease coordinates with control capture through
        // the slot and native exclusion, not the storage lock.
        self.with_commit_handle_ref(|this| {
            this.region
                .append_policy_slot()?
                .acquire_writer(ControlScope {
                    incarnation_high: this.storage_incarnation.high,
                    incarnation_low: this.storage_incarnation.low,
                    region,
                })
        })
    }
}

/// The ordinary publication machinery is also used by synchronous compaction.
/// Its capability borrows the actual GC permit and cannot yield an owned binding
/// to transaction state. A sink's lifetime is tied to this capability.
pub(crate) struct MaintenancePublication<'a> {
    binding: Arc<BoundPublication>,
    runtime: TransactionRegionRuntime,
    segment: DurableLogSegment,
    _permit: &'a PersistentGcRegionPermit,
}
impl MaintenancePublication<'_> {
    pub(crate) fn stream_id(&self) -> u32 {
        self.binding.stream_id()
    }
    pub(crate) fn txid(&self) -> u32 {
        self.binding.txid()
    }
    pub(crate) fn stream_sink<'b>(
        &'b self,
        log: &'b mut TxDurableLog,
    ) -> Result<TxDurableLogSink<'b>> {
        log.bound_stream_sink(&self.binding)
    }
    pub(crate) fn ensure_type_layout(
        &self,
        log: &mut TxDurableLog,
        layout: &PersistentTypeLayout,
    ) -> Result<()> {
        log.ensure_type_layout_for(&self.binding, layout)
    }
}
impl Drop for MaintenancePublication<'_> {
    fn drop(&mut self) {
        // The name may have durable records. Dropping a writer is not proof that
        // its history has been reclaimed, even when its final LP was durable.
        let _ = self
            .runtime
            .retire_log_segment_pending_cleanup(self.segment);
    }
}
impl TxDurableLog {
    pub(crate) fn prepare_maintenance_publication<'a>(
        &self,
        runtime: &TransactionRegionRuntime,
        permit: &'a PersistentGcRegionPermit,
        txid: u32,
    ) -> Result<MaintenancePublication<'a>> {
        // Authenticate the real admission before touching storage coordination.
        runtime.validate_capture_admission(permit)?;
        self.bootstrap_publication_allocator(runtime)?;
        ensure!(
            txid <= u32::MAX >> 1,
            "maintenance transaction ID exceeds LP encoding"
        );
        let regions = self.storage.prepare_publication_regions()?;
        regions.validate()?;
        regions.validate_allocator(runtime)?;
        let lease = regions
            .leases
            .get(regions.selected as usize)
            .context("maintenance publication requires durable storage admission")?;
        let segment = runtime.acquire_gc_log_segment(permit, lease.scope(), lease.selected())?;
        Ok(MaintenancePublication {
            binding: Arc::new(BoundPublication {
                instance: self.publication_instance,
                stream: segment.stream_id(),
                txid,
                regions,
                _permit: None,
            }),
            runtime: runtime.clone(),
            segment,
            _permit: permit,
        })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod bootstrap_tests;
