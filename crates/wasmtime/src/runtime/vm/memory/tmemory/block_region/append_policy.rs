//! Process-local writer coordination derived from selected control authority.
//! No disk selection or production recovery activation occurs here.
use super::super::recovery::committed_scan::CommittedStreamCursor;
use super::super::recovery::control::PhysicalInventory;
use super::super::recovery::control::{CertifiedResume, semantic::is_prefix_eligible_stream};
use super::*;
use crate::runtime::transaction::persist::gc_control::{
    CapturedStreamState, ControlBatchId, ControlScope,
};
use crate::runtime::transaction::addressing::SELECTED_IS_OFFSET;
use std::sync::{Mutex, OnceLock, Weak};

mod unsealed_recovery;
use unsealed_recovery::UnsealedRecoveryWitness;
mod recovery_admission;
pub(crate) use recovery_admission::{join_control_cohort, restore_control_cohort};

pub(super) mod capture;
pub(super) use capture::NativeExclusion;
pub(crate) use capture::{NativeHandleRef, NativeMutationGuard};
pub(crate) use capture::{
    CaptureAccess, CaptureBarrier, CaptureReadObservation, ControlInitializationExclusion,
    InitializationReadObservation, PendingControlRecovery, PendingRecoveryAdoption,
    PreparationExclusion, PreparedControlInstall, lookup_pending_control_cohort,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct AppendPolicyRevision {
    pub(crate) revision: u64,
    pub(crate) batch: Option<ControlBatchId>,
}

#[derive(Debug)]
pub(crate) struct RegionAppendPolicy {
    backing: StorageCoordinationKey,
    scope: ControlScope,
    selected: Arc<ValidatedControlBundle>,
}
impl RegionAppendPolicy {
    fn captured(&self, stream: u32) -> Option<&CapturedStreamState> {
        self.selected
            .streams()
            .find(|c| c.scope == self.scope && c.stream == stream)
            .map(|c| &c.state)
    }
    fn check_stream(&self, physical_stream: u32) -> Result<()> {
        let stream = physical_stream & 0x3fff_ffff;
        // The linear data role is the scheme's image log (undo or redo).
        ensure!(
            physical_stream >> 30 != crate::runtime::transaction::logging::UNUSED_IMAGE_LOG_ROLE,
            "unsupported append data role"
        );
        ensure!(
            self.captured(stream).is_some()
                || (is_application_log_stream(stream) && stream >= self.selected.birth_floor()),
            "append stream {stream:#x} in region {} is neither captured nor an authenticated untrimmed birth (floor {:#x})",
            self.scope.region,
            self.selected.birth_floor()
        );
        Ok(())
    }
    fn check_lp(&self, stream: u32, sequence: u32, entry: u32) -> Result<()> {
        self.check_stream(stream)?;
        if matches!(self.captured(stream), Some(CapturedStreamState::Closed(_)))
            && is_prefix_eligible_stream(stream)?
        {
            let start = self
                .selected
                .replay_start(self.scope, stream)?
                .context("closed append stream lacks certified start")?;
            let cut = start.closed();
            let allowed = match start.resume() {
                CertifiedResume::RetainedBoundary => {
                    sequence > cut.block_sequence
                        || (sequence == cut.block_sequence && entry >= cut.next_entry)
                }
                CertifiedResume::RequiredTail(p) => sequence >= p.sequence,
                CertifiedResume::EmptyFrontier {
                    next_log_sequence, ..
                } => sequence >= next_log_sequence,
            };
            ensure!(
                allowed,
                "append LP is covered by selected control authority"
            );
        }
        Ok(())
    }

    /// Stage the complete writer state before repair, orphan cleanup or
    /// allocator reset. This reads metadata, never object bodies or transaction
    /// contents. A provisional tail is allowed; a missing required tail isn't.
    fn refresh_states(
        &self,
        view: &BlockRegionBackendView<'_>,
    ) -> Result<BTreeMap<u32, StreamState>> {
        let physical = PhysicalInventory::scan(view, self.scope.region)?;
        ensure!(physical.scope == self.scope, "append refresh scope changed");
        let empty = Default::default();
        let mut ids: BTreeSet<u32> = physical.streams.keys().copied().collect();
        ids.extend(
            self.selected
                .streams()
                .filter(|c| c.scope == self.scope)
                .map(|c| c.stream),
        );
        let mut states = BTreeMap::new();
        for stream in ids {
            self.check_stream(stream)?;
            let actual = physical.streams.get(&stream).unwrap_or(&empty);
            let captured = self.captured(stream);
            let (log_floor, object_floor, undo_floor, log_minimum, _prefix_permission) =
                match captured {
                    Some(CapturedStreamState::Closed(cut)) => {
                        let eligible = is_prefix_eligible_stream(stream)?;
                        let next = cut
                            .closed
                            .sequence
                            .checked_add(1)
                            .context("append log floor overflow")?;
                        let minimum = if eligible {
                            let start = self
                                .selected
                                .replay_start(self.scope, stream)?
                                .context("closed append stream lacks certified start")?;
                            CommittedStreamCursor::from_certified_start(
                                view,
                                self.scope.region,
                                actual,
                                &start,
                            )?;
                            Some(match start.resume() {
                                CertifiedResume::RetainedBoundary => cut.closed.sequence,
                                CertifiedResume::RequiredTail(p) => p.sequence,
                                CertifiedResume::EmptyFrontier {
                                    next_log_sequence, ..
                                } => next_log_sequence,
                            })
                        } else {
                            None
                        };
                        (
                            next,
                            cut.next_object_data_sequence,
                            cut.next_undo_data_sequence,
                            minimum,
                            eligible,
                        )
                    }
                    Some(CapturedStreamState::GenesisRetained {
                        first_log,
                        next_log_sequence,
                        next_object_data_sequence,
                        next_undo_data_sequence,
                    }) => {
                        if let Some(anchor) = first_log {
                            let first = actual
                                .logs
                                .first()
                                .context("append genesis anchor missing")?;
                            ensure!(
                                first.block == anchor.block
                                    && first.generation == anchor.generation
                                    && first.sequence == anchor.sequence,
                                "append genesis anchor changed"
                            );
                        }
                        (
                            *next_log_sequence,
                            *next_object_data_sequence,
                            *next_undo_data_sequence,
                            None,
                            false,
                        )
                    }
                    Some(CapturedStreamState::Abandoned(abandoned)) => {
                        let e = &abandoned.endpoint;
                        (
                            e.next_log_sequence,
                            e.next_object_data_sequence,
                            e.next_undo_data_sequence,
                            Some(e.next_log_sequence),
                            false,
                        )
                    }
                    Some(CapturedStreamState::SupersededPrefix(prefix)) => {
                        let e = &prefix.endpoint;
                        let minimum = match prefix.resume {
                            crate::runtime::transaction::persist::gc_control::MaintenanceResume::RequiredTail(p) => p.sequence,
                            crate::runtime::transaction::persist::gc_control::MaintenanceResume::EmptyFrontier => e.next_log_sequence,
                        };
                        (
                            e.next_log_sequence,
                            e.next_object_data_sequence,
                            e.next_undo_data_sequence,
                            Some(minimum),
                            true,
                        )
                    }
                    None => (0, 0, 0, None, false),
                };
            // Genesis and retained maintenance have no prefix permission.
            if log_minimum.is_none() {
                ensure!(
                    actual.logs.first().is_none_or(|b| b.sequence == 0)
                        && actual
                            .logs
                            .windows(2)
                            .all(|p| p[0].sequence.checked_add(1) == Some(p[1].sequence)),
                    "untrimmed append log has a missing prefix or gap"
                );
                if let Some(previous) = self.selected.inventory(self.scope)?.streams.get(&stream) {
                    for old in &previous.logs {
                        ensure!(
                            actual.logs.iter().any(|b| b.block == old.block
                                && b.generation == old.generation
                                && b.sequence == old.sequence),
                            "retained append log identity missing"
                        );
                    }
                    // GC_COPY contains raw replacement records, not the
                    // certificate log. Its observed chunks are not semantic
                    // dependencies: a later committed certificate and seal
                    // can supersede a predecessor before this backend refreshes.
                    // Keep log checks above and allocation floors below; those
                    // neither pin obsolete bodies nor authorize retirement.
                    if !is_prefix_eligible_stream(stream)?
                        && stream != crate::runtime::transaction::GC_COPY_STREAM
                    {
                        for (seq, addr) in &previous.object_chunks {
                            ensure!(
                                actual.object_chunks.get(seq) == Some(addr),
                                "retained object chunk identity missing"
                            );
                        }
                        for (seq, addr) in &previous.undo_chunks {
                            ensure!(
                                actual.undo_chunks.get(seq) == Some(addr),
                                "retained undo chunk identity missing"
                            );
                        }
                    }
                }
            }
            let next_log = actual.next_log_sequence.max(log_floor);
            let log_tail = actual
                .logs
                .last()
                .filter(|b| {
                    b.sequence.checked_add(1) == Some(next_log)
                        && log_minimum.is_none_or(|minimum| b.sequence >= minimum)
                })
                .map(|b| b.block);
            let log_tail = match log_tail {
                Some(block) if view.log_block_header(block)?.next_block == NO_NEXT_BLOCK => {
                    Some(block)
                }
                _ => None,
            };
            states.insert(
                stream,
                StreamState {
                    next_log_block_seq: next_log,
                    current_log_block_start: log_tail,
                    ..StreamState::default()
                },
            );
            for (tag, floor, chunks, observed) in [
                (
                    0x4000_0000,
                    object_floor,
                    &actual.object_chunks,
                    actual.next_object_sequence,
                ),
                (
                    crate::runtime::transaction::logging::IMAGE_LOG_STREAM_TAG,
                    undo_floor,
                    &actual.undo_chunks,
                    actual.next_undo_sequence,
                ),
            ] {
                let next = floor.max(observed);
                let tail = chunks
                    .last_key_value()
                    .filter(|(seq, _)| {
                        seq.checked_add(1) == Some(next) && (captured.is_none() || **seq >= floor)
                    })
                    .map(|(_, (block, _))| *block);
                let tail = match tail {
                    Some(block) if view.data_chunk_header(block)?.next_chunk == NO_NEXT_BLOCK => {
                        Some(block)
                    }
                    _ => None,
                };
                states.insert(
                    tag | stream,
                    StreamState {
                        next_data_chunk_seq: next,
                        current_data_chunk_start: tail,
                        ..StreamState::default()
                    },
                );
            }
        }
        Ok(states)
    }
    pub(crate) fn selected(&self) -> &ValidatedControlBundle {
        &self.selected
    }
    pub(crate) fn scope(&self) -> ControlScope {
        self.scope
    }
    fn derive(
        backing: StorageCoordinationKey,
        view: &BlockRegionBackendView<'_>,
        region: u32,
        selected: Arc<ValidatedControlBundle>,
    ) -> Result<Arc<Self>> {
        let physical = PhysicalInventory::scan(view, region)?;
        selected.validate_inventory(view, &physical)?;
        selected.inventory(physical.scope)?;
        Ok(Arc::new(Self {
            backing,
            scope: physical.scope,
            selected,
        }))
    }
}

#[derive(Debug, Default)]
struct SharedState {
    revision: AppendPolicyRevision,
    policy: Option<Arc<RegionAppendPolicy>>,
    scope: Option<ControlScope>,
    active_writers: u64,
    recovery_required: bool,
    authority_required: bool,
    // Refreshed under the storage-operation lock. A refresh must invalidate
    // this observation or revalidate its exact cold-recovery witness. Control
    // allocation always invalidates it.
    unsealed_verified: bool,
    unsealed_recovery: Option<UnsealedRecoveryWitness>,
    issuer: Option<Arc<SharedIssuerBinding>>,
    // A cold restoration installed this slot's authority. It stays current
    // for the slot's lifetime, so later handles join instead of restoring.
    restored: bool,
}

#[derive(Debug)]
struct SharedIssuerBinding {
    cohort: Vec<(StorageCoordinationKey, ControlScope)>,
    issuer: Arc<crate::runtime::transaction::DurableStreamIssuer>,
}

#[derive(Debug)]
pub(crate) struct AppendPolicySlot {
    // Every operation reads the identity; the state mutex and `plain` change
    // on every policy acquire and release, so each has lines of its own.
    backing: StorageCoordinationKey,
    incarnation: StorageIncarnation,
    state: super::arenas::CachePadded<Mutex<SharedState>>,
    native: Arc<NativeExclusion>,
    /// Lock-free snapshot of the common state, for the per-operation checks:
    /// `revision + 1` while no policy or control batch is installed, the
    /// unsealed scan is verified and nothing requires recovery or authority;
    /// 0 otherwise (readers then take the mutex). Republished as every state
    /// guard drops.
    plain: super::arenas::CachePadded<core::sync::atomic::AtomicU64>,
}

/// The slot's state mutex; republishes `AppendPolicySlot::plain` on drop.
struct SlotStateGuard<'a> {
    slot: &'a AppendPolicySlot,
    state: Option<std::sync::MutexGuard<'a, SharedState>>,
}
impl core::ops::Deref for SlotStateGuard<'_> {
    type Target = SharedState;
    fn deref(&self) -> &SharedState {
        self.state.as_ref().unwrap()
    }
}
impl core::ops::DerefMut for SlotStateGuard<'_> {
    fn deref_mut(&mut self) -> &mut SharedState {
        self.state.as_mut().unwrap()
    }
}
impl Drop for SlotStateGuard<'_> {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            let plain = state.policy.is_none()
                && state.revision.batch.is_none()
                && state.unsealed_verified
                && !state.recovery_required
                && !state.authority_required;
            self.slot.plain.store(
                if plain { state.revision.revision.saturating_add(1) } else { 0 },
                core::sync::atomic::Ordering::SeqCst,
            );
        }
    }
}

type Registry = BTreeMap<(StorageCoordinationKey, StorageIncarnation), Weak<AppendPolicySlot>>;
static SLOTS: OnceLock<Mutex<Registry>> = OnceLock::new();

impl AppendPolicySlot {
    /// The caller holds every canonical operation lock while authenticating
    /// physical frontiers and attaching the issuer. Never split an existing
    /// cohort into independent numeric namespaces on partial reopen.
    pub(crate) fn share_stream_issuer(
        participants: &[(Arc<Self>, ControlScope)],
        floor: u32,
    ) -> Result<Arc<crate::runtime::transaction::DurableStreamIssuer>> {
        use crate::runtime::transaction::DurableStreamIssuer;
        ensure!(
            !participants.is_empty(),
            "shared stream issuer requires storage cohort"
        );
        let mut seen = BTreeSet::new();
        for (i, (slot, scope)) in participants.iter().enumerate() {
            ensure!(
                scope.region as usize == i
                    && scope.incarnation_high == slot.incarnation.high
                    && scope.incarnation_low == slot.incarnation.low,
                "shared issuer scope mismatch"
            );
            ensure!(
                seen.insert(slot.backing.clone()),
                "shared issuer repeats physical backing"
            );
        }
        let cohort: Vec<_> = participants
            .iter()
            .map(|(slot, scope)| (slot.backing.clone(), *scope))
            .collect();
        let mut order: Vec<_> = (0..participants.len()).collect();
        order.sort_by(|a, b| participants[*a].0.backing.cmp(&participants[*b].0.backing));
        // Commit operations no longer take the operation locks the caller
        // holds: wait for in-flight ones and hold new ones off instead.
        let _drains: Vec<_> = order
            .iter()
            .map(|i| {
                crate::runtime::vm::block_region::arenas::CommitGate::drain(
                    &crate::runtime::vm::block_region::arenas::HandleRef::new(
                        participants[*i].0.native.commit_gate().clone(),
                    ),
                )
            })
            .collect();
        let mut states = Vec::with_capacity(order.len());
        for i in &order {
            states.push(participants[*i].0.lock()?);
        }
        let mut natives = Vec::with_capacity(order.len());
        for i in &order {
            natives.push(participants[*i].0.native.check_unclaimed_exclusive()?);
        }
        let selected = states[0].policy.as_ref().map(|p| p.selected.id());
        let existing = states.iter().find_map(|s| s.issuer.clone());
        for ((i, state), native) in order.iter().zip(&states).zip(&natives) {
            ensure!(
                !state.recovery_required && native.active_total() == 0,
                "shared issuer requires quiescent backing coordination"
            );
            ensure!(
                state.scope.is_none_or(|scope| scope == participants[*i].1),
                "shared issuer region binding changed"
            );
            ensure!(
                state.policy.as_ref().map(|p| p.selected.id()) == selected,
                "shared issuer selected cohort mismatch"
            );
            if let Some(policy) = &state.policy {
                ensure!(
                    policy.selected.contract().regions.len() == participants.len()
                        && policy
                            .selected
                            .contract()
                            .regions
                            .iter()
                            .zip(participants)
                            .all(|(scope, (_, actual))| scope == actual),
                    "shared issuer requires complete selected cohort"
                );
            }
            if let Some(existing) = &existing {
                ensure!(
                    state
                        .issuer
                        .as_ref()
                        .is_some_and(|binding| Arc::ptr_eq(binding, existing))
                        && existing.cohort == cohort,
                    "shared issuer cannot split or overlap an established cohort"
                );
            } else {
                ensure!(
                    state.active_writers == 0,
                    "initial shared issuer attachment requires no live writers"
                );
            }
        }
        if let Some(existing) = existing {
            existing.issuer.advance_floor(floor)?;
            return Ok(existing.issuer.clone());
        }
        let issuer = Arc::new(DurableStreamIssuer::new(floor));
        issuer.advance_floor(floor)?;
        let binding = Arc::new(SharedIssuerBinding {
            cohort,
            issuer: issuer.clone(),
        });
        for (i, state) in order.iter().zip(&mut states) {
            state.scope = Some(participants[*i].1);
            state.issuer = Some(binding.clone());
        }
        Ok(issuer)
    }
    fn shared(
        backing: StorageCoordinationKey,
        incarnation: StorageIncarnation,
    ) -> Result<Arc<Self>> {
        let mut registry = SLOTS
            .get_or_init(|| Mutex::new(BTreeMap::new()))
            .lock()
            .map_err(|_| crate::format_err!("append policy registry poisoned"))?;
        let key = (backing.clone(), incarnation);
        if let Some(slot) = registry.get(&key).and_then(Weak::upgrade) {
            return Ok(slot);
        }
        let native = NativeExclusion::shared(backing.clone())?;
        let slot = Arc::new(Self {
            native,
            backing,
            incarnation,
            state: super::arenas::CachePadded(Mutex::new(SharedState::default())),
            plain: super::arenas::CachePadded(core::sync::atomic::AtomicU64::new(0)),
        });
        registry.insert(key, Arc::downgrade(&slot));
        Ok(slot)
    }
    fn lock(&self) -> Result<SlotStateGuard<'_>> {
        self.lock_as("w_policy_slot")
    }
    /// `lock`, timed under its call site's name.
    fn lock_as(&self, what: &'static str) -> Result<SlotStateGuard<'_>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new(what);
        let state = self
            .state
            .lock()
            .map_err(|_| crate::format_err!("append policy coordinator poisoned"))?;
        Ok(SlotStateGuard {
            slot: self,
            state: Some(state),
        })
    }
    /// The plain revision (see `plain`), if the state is plain.
    fn plain_revision(&self) -> Option<AppendPolicyRevision> {
        match self.plain.load(core::sync::atomic::Ordering::SeqCst) {
            0 => None,
            plus_one => Some(AppendPolicyRevision {
                revision: plus_one - 1,
                batch: None,
            }),
        }
    }
    pub(crate) fn revision(&self) -> Result<AppendPolicyRevision> {
        if let Some(revision) = self.plain_revision() {
            return Ok(revision);
        }
        Ok(self.lock_as("w_policy_revision")?.revision)
    }
    /// The shared stream issuer's next stream, if one is attached.
    #[cfg(test)]
    pub(crate) fn shared_issuer_next(&self) -> Result<Option<u32>> {
        self.lock()?
            .issuer
            .as_ref()
            .map(|binding| binding.issuer.next_stream_id())
            .transpose()
    }
    #[cfg(test)]
    pub(crate) fn active_writers_for_test(&self) -> Result<u64> {
        Ok(self.lock()?.active_writers)
    }
    pub(crate) fn policy(&self) -> Result<Option<Arc<RegionAppendPolicy>>> {
        if self.plain_revision().is_some() {
            return Ok(None);
        }
        Ok(self.lock_as("w_policy_policy")?.policy.clone())
    }
    pub(crate) fn acquire_writer(
        self: &Arc<Self>,
        scope: ControlScope,
    ) -> Result<OwnedAppendLease> {
        ensure!(
            scope.incarnation_high == self.incarnation.high
                && scope.incarnation_low == self.incarnation.low,
            "append lease incarnation mismatch"
        );
        let mut state = self.lock_as("w_policy_acquire")?;
        let mut native = self.native.check_unclaimed()?;
        ensure!(
            !state.recovery_required,
            "append coordinator requires publication recovery"
        );
        ensure!(
            state.policy.is_some() || !state.authority_required,
            "control authority requires validated append policy installation"
        );
        ensure!(
            state.scope.is_none_or(|bound| bound == scope),
            "append lease region binding mismatch"
        );
        let active = state
            .active_writers
            .checked_add(1)
            .context("append lease counter overflow")?;
        let native_active = native
            .append_leases
            .checked_add(1)
            .context("native append lease counter overflow")?;
        let lease = OwnedAppendLease {
            slot: self.clone(),
            scope,
            revision: state.revision,
            policy: state.policy.clone(),
        };
        native.append_leases = native_active;
        state.active_writers = active;
        state.scope = Some(scope);
        Ok(lease)
    }
    pub(crate) fn install(&self, policy: Arc<RegionAppendPolicy>) -> Result<AppendPolicyRevision> {
        ensure!(
            policy.backing == self.backing
                && policy.scope.incarnation_high == self.incarnation.high
                && policy.scope.incarnation_low == self.incarnation.low,
            "append policy backing mismatch"
        );
        let mut state = self.lock()?;
        ensure!(
            !state.recovery_required,
            "publication recovery must precede policy installation"
        );
        ensure!(
            state.scope.is_none_or(|scope| scope == policy.scope),
            "append policy region binding mismatch"
        );
        if let Some(old) = &state.policy {
            let a = old.selected.id();
            let b = policy.selected.id();
            ensure!(
                a.scope == b.scope && b.serial >= a.serial && (b.serial != a.serial || b == a),
                "append policy selected batch regressed or conflicted"
            );
            if a == b {
                return Ok(state.revision);
            }
        }
        let _native = self.native.check_unclaimed()?;
        ensure!(
            state.active_writers == 0,
            "live append leases prevent policy replacement"
        );
        let revision = AppendPolicyRevision {
            revision: state
                .revision
                .revision
                .checked_add(1)
                .context("append policy revision exhausted")?,
            batch: Some(policy.selected.id()),
        };
        state.scope = Some(policy.scope);
        state.policy = Some(policy);
        state.revision = revision;
        Ok(revision)
    }
    /// Whether `verify_unsealed` can answer without scanning.
    fn unsealed_verified(&self) -> Result<bool> {
        if self.plain_revision().is_some() {
            return Ok(true);
        }
        let state = self.lock()?;
        Ok(state.policy.is_some() || state.unsealed_verified)
    }
    fn verify_unsealed(&self, view: &BlockRegionBackendView<'_>) -> Result<()> {
        if self.plain_revision().is_some() {
            return Ok(());
        }
        {
            let state = self.lock()?;
            if state.policy.is_some() || state.unsealed_verified {
                return Ok(());
            }
            ensure!(
                !state.authority_required,
                "control headers require validated append policy; unsealed fallback rejected"
            );
        }
        #[cfg(test)]
        let started = std::time::Instant::now();
        #[cfg(test)]
        let _timer = scopeguard_timer(started);
        let mapped = MappedGcReadBackend::from_view(view)?;
        let actual = BlockRegionBackendView::new(&mapped);
        for block in 0..actual.num_blocks() {
            let meta = actual.block_meta(u32::try_from(block)?)?;
            if !meta.is_active_or_sealed()? {
                continue;
            }
            let control = match meta.kind()? {
                BlockKind::Log => {
                    matches!(meta.owner_thread, GC_CONTROL_STREAM | GC_CARRIER_STREAM)
                }
                BlockKind::ObjectData => matches!(
                    meta.owner_thread & 0x3fff_ffff,
                    GC_CONTROL_STREAM | GC_CARRIER_STREAM
                ),
                _ => false,
            };
            if control {
                self.lock()?.authority_required = true;
                break;
            }
        }
        let mut state = self.lock()?;
        ensure!(
            state.policy.is_some() || !state.authority_required,
            "control headers require validated append policy; unsealed fallback rejected"
        );
        state.unsealed_verified = true;
        Ok(())
    }
    fn invalidate_unsealed(&self, control_allocation: bool) -> Result<()> {
        let mut state = self.lock()?;
        state.unsealed_verified = false;
        state.authority_required |= control_allocation;
        if control_allocation {
            state.unsealed_recovery = None;
        }
        Ok(())
    }
    pub(super) fn writer_state(
        &self,
    ) -> Result<(AppendPolicyRevision, Option<Arc<RegionAppendPolicy>>)> {
        if let Some(revision) = self.plain_revision() {
            return Ok((revision, None));
        }
        let state = self.lock_as("w_policy_writer_state")?;
        ensure!(
            !state.recovery_required,
            "append coordinator requires publication recovery"
        );
        Ok((state.revision, state.policy.clone()))
    }
}

#[derive(Debug)]
#[must_use = "the append lease retains cohort admission until publication terminal handling"]
pub(crate) struct OwnedAppendLease {
    slot: Arc<AppendPolicySlot>,
    scope: ControlScope,
    revision: AppendPolicyRevision,
    policy: Option<Arc<RegionAppendPolicy>>,
}
impl OwnedAppendLease {
    pub(crate) fn validate_execution_owner(
        &self,
        owner: &Arc<StorageExecutionOwner>,
    ) -> Result<()> {
        self.validate()?;
        check_storage_execution_owner(&self.slot.backing, Some(owner))
    }
    pub(crate) fn scope(&self) -> ControlScope {
        self.scope
    }
    pub(crate) fn revision(&self) -> AppendPolicyRevision {
        self.revision
    }
    pub(crate) fn selected(&self) -> Option<&ValidatedControlBundle> {
        self.policy.as_deref().map(RegionAppendPolicy::selected)
    }
    pub(crate) fn policy(&self) -> Option<&Arc<RegionAppendPolicy>> {
        self.policy.as_ref()
    }
    pub(crate) fn validate(&self) -> Result<()> {
        // A plain snapshot has no recovery pending, and its revision only
        // moves forward. The scope is fixed once bound, and acquiring this
        // lease bound it, so a matching plain revision is the whole check.
        if self.slot.plain_revision() == Some(self.revision) {
            return Ok(());
        }
        let state = self.slot.lock_as("w_policy_validate")?;
        ensure!(
            !state.recovery_required
                && state.revision == self.revision
                && state.scope == Some(self.scope),
            "append lease no longer matches installed authority"
        );
        Ok(())
    }
    pub(crate) fn mark_recovery_required(&self) -> Result<()> {
        self.slot.lock()?.recovery_required = true;
        Ok(())
    }
}
impl Drop for OwnedAppendLease {
    fn drop(&mut self) {
        let _timed =
            crate::runtime::vm::block_region::wait_timer::Timed::new("w_policy_release");
        let mut state = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active_writers = state
            .active_writers
            .checked_sub(1)
            .expect("append lease released twice");
        self.slot.native.release_append_lease();
    }
}

macro_rules! native_policy_accessors {
    ($region:ty, $backing:expr, $($mapping:ident).+) => {
        impl $region {
            pub(super) fn native_mutation_guard(&self) -> Result<NativeMutationGuard> {
                self.$($mapping).+.native_mutation_guard()
            }
            pub(super) fn preparation_live_guard(&self) -> Result<Option<capture::PreparationLiveGuard>> {
                self.$($mapping).+.preparation_live_guard()
            }
            /// Borrowed: every handle of a backing shares the slot, so a
            /// clone per call would bounce its reference count between workers.
            pub(super) fn raw_append_policy_slot(&self) -> Result<&Arc<AppendPolicySlot>> {
                let backing = ($backing)(self)?;
                let incarnation = self.storage_incarnation()?;
                // The process-wide slot registry is consulted only until this
                // handle has its slot; the identity checks below still run.
                let slot = match self.append_policy_slot.get() {
                    Some(slot) => slot,
                    None => {
                        let candidate = AppendPolicySlot::shared(backing.clone(), incarnation)?;
                        self.append_policy_slot.get_or_init(|| candidate)
                    }
                };
                ensure!(
                    slot.backing == backing && slot.incarnation == incarnation,
                    "native append backing changed"
                );
                Ok(slot)
            }
            /// Arenas to hold while scanning the block table for control
            /// blocks: all of them, unless this handle already holds one (an
            /// exclusive lock then could deadlock against another handle).
            /// The scan looks only for GC control blocks, which only drained
            /// maintenance creates, so reading alongside commits cannot miss one.
            fn unsealed_scan_arenas(&self) -> Result<Option<crate::runtime::vm::block_region::arenas::ArenaGuard>> {
                if self.holds_any_arena()? {
                    return Ok(None);
                }
                Ok(Some(self.exclusive_arenas_ref()?))
            }
            pub(crate) fn append_policy_slot(&self) -> Result<Arc<AppendPolicySlot>> {
                let slot = self.raw_append_policy_slot()?;
                let _arenas = if slot.unsealed_verified()? {
                    None
                } else {
                    self.unsealed_scan_arenas()?
                };
                slot.verify_unsealed(&self.view())?;
                Ok(slot.clone())
            }
            /// Initialization observes physical headers through its ranged
            /// cursor before deciding the ordinary unsealed-policy gates.
            /// This accessor grants neither append nor preparation authority.
            pub(crate) fn control_initialization_slot(&self) -> Result<Arc<AppendPolicySlot>> {
                self.raw_append_policy_slot().cloned()
            }
            pub(crate) fn prepare_append_policy(
                &self,
                selected: Arc<ValidatedControlBundle>,
                region: u32,
            ) -> Result<Arc<RegionAppendPolicy>> {
                RegionAppendPolicy::derive(($backing)(self)?, &self.view(), region, selected)
            }
            pub(crate) fn install_append_policy(
                &self,
                policy: Arc<RegionAppendPolicy>,
            ) -> Result<AppendPolicyRevision> {
                self.raw_append_policy_slot()?.install(policy)
            }
            pub(super) fn prepare_policy_refresh(
                &self,
            ) -> Result<(AppendPolicyRevision, Option<BTreeMap<u32, StreamState>>)> {
                self.prepare_policy_refresh_from(&self.view())
            }
            pub(super) fn prepare_policy_refresh_from(
                &self,
                view: &BlockRegionBackendView<'_>,
            ) -> Result<(AppendPolicyRevision, Option<BTreeMap<u32, StreamState>>)> {
                let slot = self.raw_append_policy_slot()?;
                // A control allocation invalidates the shared slot itself, so
                // only another handle's stores can make the cached unsealed
                // verification stale.
                if crate::runtime::transaction::addressing::SELECTED_IS_OFFSET {
                    slot.refresh_unsealed_observation(&self.view(), view)?;
                } else if !self.rebuild_after_own_stores_only {
                    slot.invalidate_unsealed(false)?;
                }
                let (revision, policy) = slot.writer_state()?;
                let states = policy
                    .map(|policy| policy.refresh_states(view))
                    .transpose()?;
                Ok((revision, states))
            }
            /// A changed shared revision follows the existing locked-refresh
            /// route before allocating. Direct paths never normalize stale RAM
            /// state silently after another alias installs authority.
            pub(super) fn policy_requires_refresh(&self, stream: u32) -> Result<bool> {
                let slot = self.raw_append_policy_slot()?;
                let (revision, policy) = slot.writer_state()?;
                if let Some(policy) = policy {
                    policy.check_stream(stream)?;
                    ensure!(!policy.captured(stream & 0x3fff_ffff).is_some_and(|state| state.is_abandoned()), "abandoned captured stream is permanently closed to append");
                    return Ok(revision != self.append_policy_revision);
                }
                if is_application_log_stream(stream & 0x3fff_ffff) {
                    let _arenas = if slot.unsealed_verified()? {
                        None
                    } else {
                        self.unsealed_scan_arenas()?
                    };
                    slot.verify_unsealed(&self.view())?;
                }
                Ok(false)
            }
            pub(super) fn policy_before_append(&self, stream: u32) -> Result<()> {
                ensure!(
                    !self.policy_requires_refresh(stream)?,
                    "append policy revision changed; locked refresh required"
                );
                Ok(())
            }
            pub(super) fn policy_check_data_kind(
                &self,
                stream: u32,
                kind: BlockKind,
            ) -> Result<()> {
                if self.raw_append_policy_slot()?.policy()?.is_some() {
                    let expected = match kind {
                        BlockKind::ObjectData => 1,
                        BlockKind::LinearUndo => 2,
                        BlockKind::RedoLog => 3,
                        _ => bail!("unsupported append data kind"),
                    };
                    ensure!(
                        stream >> 30 == expected,
                        "append data namespace does not match record kind"
                    );
                }
                Ok(())
            }
            pub(super) fn policy_check_log_role(&self, stream: u32) -> Result<()> {
                if self.raw_append_policy_slot()?.policy()?.is_some() {
                    ensure!(
                        stream >> 30 == 0,
                        "append log namespace carries a data role"
                    );
                }
                Ok(())
            }
            pub(super) fn policy_before_allocation(
                &self,
                stream: u32,
                sequence: u32,
                log: bool,
            ) -> Result<()> {
                self.policy_before_append(stream)?;
                let slot = self.raw_append_policy_slot()?;
                if slot.policy()?.is_some() {
                    ensure!(
                        if log {
                            stream >> 30 == 0
                        } else {
                            stream >> 30 == 1
                                || stream >> 30 == crate::runtime::transaction::logging::IMAGE_LOG_STREAM_TAG >> 30
                        },
                        "append allocation namespace does not match role"
                    );
                    let state = self.streams.get(&stream).copied().unwrap_or_default();
                    let expected = if log {
                        state.next_log_block_seq
                    } else {
                        state.next_data_chunk_seq
                    };
                    ensure!(
                        sequence == expected,
                        "append allocation does not match restored sequence floor"
                    );
                }
                if matches!(stream & 0x3fff_ffff, GC_CONTROL_STREAM | GC_CARRIER_STREAM) {
                    // Before metadata can become visible through any alias.
                    // Failure retains conservative authority-required state.
                    slot.invalidate_unsealed(true)?;
                }
                Ok(())
            }
            pub(super) fn policy_before_lp(
                &self,
                stream: u32,
                receipt: NativeLogAppendReceipt,
            ) -> Result<()> {
                self.policy_before_append(stream)?;
                if let Some(policy) = self.raw_append_policy_slot()?.policy()? {
                    policy.check_lp(stream, receipt.sequence(), receipt.entry())?;
                }
                Ok(())
            }
        }
    };
}
native_policy_accessors!(
    FileBackedMemoryBlockRegion,
    |region: &FileBackedMemoryBlockRegion| region.mapping.storage_coordination_key(),
    mapping
);
native_policy_accessors!(
    DaxPmemBlockRegion,
    |region: &DaxPmemBlockRegion| region.mapping.mapping.storage_coordination_key(),
    mapping.mapping
);

#[cfg(test)]
mod tests;

#[cfg(test)]
mod capture_alias_tests;

#[cfg(test)]
mod capture_protocol_tests;

/// Test-only: report a full unsealed-region scan's duration when dropped.
#[cfg(test)]
fn scopeguard_timer(started: std::time::Instant) -> impl Drop {
    struct Timer(std::time::Instant);
    impl Drop for Timer {
        fn drop(&mut self) {
            super::image_refresh_counter::unsealed_scan_took(self.0.elapsed().as_nanos() as u64);
        }
    }
    Timer(started)
}
