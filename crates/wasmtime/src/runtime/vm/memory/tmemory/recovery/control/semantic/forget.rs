//! Accepted scan_stream_forgetting transition, bound to actual selected authority.
//!
//! A is already selected and permits total absence. Only after all physical
//! roles have disappeared may B omit a scoped application name. No durable
//! per-name tombstone, fabricated stream ID, or canonical-origin rebase exists.
//!
//! Scoped anonymous counts preserve totals after names disappear. The
//! barrier's owner-authenticated forgetting_runtime_snapshot accessor checks
//! real source/assignment state. Its zero-source-lease/intent check is
//! conservative and must run under actual GC/session admission, not a caller flag.
//! Full inventory scans are O(physical metadata); witness storage is O(omissions).

use super::*;
use crate::runtime::vm::block_region::CaptureBarrier;

/// Private construction and a borrowed real barrier prevent a bare omitted-name
/// vector from granting permission. This is writer preflight, not reader authority
/// or permission to retire bytes: the bytes must already be durably absent.
#[derive(Debug)]
pub(crate) struct StreamForgettingWitness<'capture, 'gc> {
    barrier: &'capture CaptureBarrier<'gc>,
    prior: ControlBatchId,
    omitted: BTreeMap<(ControlScope, u32), u64>,
    transferred: BTreeMap<ControlScope, u64>,
    global_floor: u32,
}

impl<'capture, 'gc> StreamForgettingWitness<'capture, 'gc> {
    /// Derive every currently eligible omission from the selected authority and
    /// authenticated storage/runtime observations. No caller-provided candidates,
    /// rollback flag, pin count, or complete-capture assertion is accepted.
    pub(crate) fn read(
        barrier: &'capture CaptureBarrier<'gc>,
        reader: &GcPageReader,
        publisher_region: u32,
    ) -> Result<Self> {
        barrier.validate_reader(reader)?;
        let prior = ValidatedControlBundle::read_selected(reader, publisher_region)?
            .context("forgetting requires a previously selected complete authority")?;
        let runtime = barrier.forgetting_runtime_snapshot()?;
        let floor = prior.birth_floor();
        ensure!(
            runtime.next_stream_id >= floor,
            "forgetting issuer floor regressed"
        );
        ensure!(
            prior.contract.dependencies == CaptureDependencyPolicy::RetainImmutableLayouts,
            "forgetting requires discharged PGC dependencies"
        );
        check_no_new_pgc_dependencies(&prior)?;
        let nonfree_names = nonfree_application_names(reader)?;
        let mut omitted = BTreeMap::new();
        let mut transferred = BTreeMap::<ControlScope, u64>::new();
        for captured in prior.streams() {
            if !closed_cuts::is_application_log_stream(captured.stream)
                || !permits_total_absence(&captured.state)
                || captured.stream >= floor
            {
                continue;
            }
            // Global names can have regional records. A scope-local negative
            // lookup must not hide another region's log/object/undo headers.
            if nonfree_names.contains(&captured.stream)
                || prior
                    .inventories
                    .values()
                    .any(|i| i.streams.contains_key(&captured.stream))
                || runtime
                    .assigned
                    .iter()
                    .any(|(lease, _)| lease.stream_id() == captured.stream)
                || prior
                    .copies()
                    .any(|copy| copy.certificate().origin.stream == captured.stream)
            {
                continue;
            }
            let count = captured.state.application_commits();
            omitted.insert((captured.scope, captured.stream), count);
            let total = transferred.entry(captured.scope).or_default();
            *total = total
                .checked_add(count)
                .context("forgotten application count overflow")?;
        }
        barrier.validate_reader(reader)?;
        // Exclude a disappearing/reappearing assignment and unresolved source
        // activity between inventory observation and witness return.
        let current = barrier.forgetting_runtime_snapshot()?;
        ensure!(
            current.next_stream_id >= runtime.next_stream_id,
            "forgetting issuer changed backwards"
        );
        ensure!(
            current.assigned.iter().all(|(lease, _)| !omitted
                .keys()
                .any(|(_, stream)| *stream == lease.stream_id())),
            "forgetting stream acquired a lease"
        );
        Ok(Self {
            barrier,
            prior: prior.id(),
            omitted,
            transferred,
            global_floor: floor,
        })
    }

    /// Produce the exact structural successor contract/count inputs. Neither
    /// these inputs nor this witness grants semantic authority before a seal.
    pub(crate) fn project(
        &self,
        prior: &ValidatedControlBundle,
    ) -> Result<(CaptureContract, Vec<ControlFloors>)> {
        ensure!(
            prior.id() == self.prior,
            "forgetting witness belongs to another seal"
        );
        let mut contract = prior.contract.clone();
        contract
            .streams
            .retain(|s| !self.omitted.contains_key(&(s.scope, s.stream)));
        let mut floors = Vec::with_capacity(prior.floors.len());
        for old in prior.floors() {
            let mut next = old.clone();
            next.forgotten_application_commits = old
                .forgotten_application_commits
                .checked_add(self.transferred.get(&old.scope).copied().unwrap_or(0))
                .context("anonymous application count overflow")?;
            // Total does not change merely because names disappear.
            floors.push(next);
        }
        Ok((contract, floors))
    }

    /// Recheck immediately before publication/reservation handoff while the
    /// witness still borrows its actual barrier. New closure/body observations
    /// must not replace these lifetime/exclusion checks.
    pub(super) fn validate(
        &self,
        reader: &GcPageReader,
        prior: &ValidatedControlBundle,
        next: &CaptureContract,
        floors: &[ControlFloors],
    ) -> Result<()> {
        self.barrier.validate_reader(reader)?;
        ensure!(
            prior.id() == self.prior && next.regions == prior.contract.regions,
            "forgetting authority or mapped scopes changed"
        );
        let fresh = ValidatedControlBundle::read_selected(reader, self.prior.scope.region)?
            .context("forgetting selected authority disappeared")?;
        ensure!(
            fresh.envelope() == prior.envelope()
                && fresh.selected_seal.position == prior.selected_seal.position,
            "forgetting newest authority changed"
        );
        check_no_new_pgc_dependencies(&fresh)?;
        let runtime = self.barrier.forgetting_runtime_snapshot()?;
        let nonfree_names = nonfree_application_names(reader)?;
        ensure!(
            runtime.next_stream_id >= self.global_floor,
            "forgetting issuer regressed"
        );
        let expected: BTreeSet<_> = prior
            .streams()
            .filter(|s| !self.omitted.contains_key(&(s.scope, s.stream)))
            .map(|s| (s.scope, s.stream))
            .collect();
        let actual: BTreeSet<_> = next.streams.iter().map(|s| (s.scope, s.stream)).collect();
        ensure!(
            expected.is_subset(&actual),
            "forgetting proposal drops an uncertified name"
        );
        for (&(scope, stream), &count) in &self.omitted {
            ensure!(
                !nonfree_names.contains(&stream),
                "forgotten stream has active or retired allocation metadata"
            );
            ensure!(
                !actual.contains(&(scope, stream)),
                "forgetting transfer still retains descriptor"
            );
            ensure!(
                fresh
                    .inventories
                    .values()
                    .all(|i| !i.streams.contains_key(&stream)),
                "forgotten stream still has physical headers"
            );
            ensure!(
                !runtime
                    .assigned
                    .iter()
                    .any(|(lease, _)| lease.stream_id() == stream),
                "forgotten stream still assigned"
            );
            ensure!(
                !fresh
                    .copies()
                    .any(|c| c.certificate().origin.stream == stream),
                "forgotten stream remains a canonical copy origin"
            );
            let old = fresh
                .stream(scope, stream)
                .context("forgetting prior descriptor disappeared")?;
            ensure!(
                permits_total_absence(&old.state) && old.state.application_commits() == count,
                "forgetting prior absence/count changed"
            );
        }
        let mut seen = BTreeSet::new();
        for f in floors {
            ensure!(seen.insert(f.scope), "duplicate forgetting scoped floor");
            let old = prior
                .floors
                .get(&f.scope)
                .context("unknown forgetting scope")?;
            let anonymous = old
                .forgotten_application_commits
                .checked_add(self.transferred.get(&f.scope).copied().unwrap_or(0))
                .context("forgotten count overflow")?;
            ensure!(
                f.forgotten_application_commits == anonymous
                    && f.next_stream_id >= self.global_floor,
                "forgetting count transfer or global floor mismatch"
            );
            let named = next
                .streams
                .iter()
                .filter(|s| s.scope == f.scope && closed_cuts::is_application_log_stream(s.stream))
                .try_fold(0u64, |sum, s| {
                    sum.checked_add(s.state.application_commits())
                        .context("named application count overflow")
                })?;
            ensure!(
                anonymous.checked_add(named) == Some(f.application_commits)
                    && f.application_commits >= old.application_commits,
                "forgetting lost or duplicated application commits"
            );
        }
        ensure!(
            seen.len() == prior.floors.len(),
            "forgetting omits scoped count floors"
        );
        self.barrier.validate_reader(reader)
    }

    /// Accessible only inside semantic validation, never a public omission oracle.
    pub(super) fn omits(&self, scope: ControlScope, stream: u32) -> bool {
        self.omitted.contains_key(&(scope, stream))
    }
}

fn permits_total_absence(state: &CapturedStreamState) -> bool {
    matches!(
        state,
        CapturedStreamState::Abandoned(_)
            | CapturedStreamState::Closed(ControlCut {
                resume: ControlResume::FullyRetiredEmpty { .. },
                ..
            })
    )
}

fn check_no_new_pgc_dependencies(prior: &ValidatedControlBundle) -> Result<()> {
    ensure!(
        prior.contract.dependencies == CaptureDependencyPolicy::RetainImmutableLayouts,
        "forgetting cannot discard retained PGC frontier dependencies"
    );
    for scope in &prior.contract.regions {
        let inventory = prior.inventory(*scope)?;
        if let Some(physical) = inventory.streams.get(&PAGED_GC_STREAM) {
            let reset = prior
                .pgc_supersession(*scope)?
                .context("forgetting lacks prior PGC reset")?;
            ensure!(
                physical
                    .logs
                    .iter()
                    .all(|b| b.sequence < reset.endpoint.next_log_sequence)
                    && physical
                        .object_chunks
                        .keys()
                        .all(|seq| *seq < reset.endpoint.next_object_data_sequence)
                    && physical
                        .undo_chunks
                        .keys()
                        .all(|seq| *seq < reset.endpoint.next_undo_data_sequence),
                "new PGC progress still depends on inventoried stream frontier"
            );
        }
    }
    Ok(())
}

/// PhysicalInventory omits Retired cells. Forgetting must also exclude those:
/// a submitted/incomplete retirement is not durable absence. Free cells may
/// retain stale payload bytes, but have no allocated owner and cannot reappear
/// below the restored global name floor through a legitimate allocation.
fn nonfree_application_names(reader: &GcPageReader) -> Result<BTreeSet<u32>> {
    use super::super::super::super::durable_log::BlockState;
    let mut names = BTreeSet::new();
    for region in 0..reader.region_count()? {
        reader.with_region_view(region, |view| {
            for block in 0..view.num_blocks() {
                let meta = view.block_meta(u32::try_from(block)?)?;
                if meta.state()? != BlockState::Free
                    && matches!(
                        meta.kind()?,
                        BlockKind::Log | BlockKind::ObjectData | BlockKind::LinearUndo
                    )
                {
                    let stream = meta.owner_thread & 0x3fff_ffff;
                    if closed_cuts::is_application_log_stream(stream) {
                        names.insert(stream);
                    }
                }
            }
            Ok(())
        })?;
    }
    Ok(names)
}
