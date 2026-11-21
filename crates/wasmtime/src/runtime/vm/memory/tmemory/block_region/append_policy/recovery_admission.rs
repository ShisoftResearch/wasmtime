//! Cohort writer restoration and joining. Cold restoration re-derives the
//! authority from the image: fresh semantic selection precedes the first shared
//! policy/map publication, and no region is independently made appendable.
//! Joining adopts the authority this process already holds for the cohort.
use super::*;
use crate::runtime::transaction::persist::GcPageReader;
use crate::runtime::vm::block_region::ControlRegionWriter;

/// How a new handle enters its storage cohort's writer authority.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CohortEntry {
    /// Re-derive the authority from the image; requires an idle cohort.
    Restore,
    /// Adopt the authority this process holds for the cohort, else restore.
    Join,
}

/// Cold restoration: re-derive the cohort's writer authority from the image.
///
/// It scans a stable image and may install a new policy revision, so it
/// refuses a cohort with live mutations or append leases, and a quarantined one.
pub(crate) fn restore_control_cohort(
    reader: &GcPageReader,
    writers: Vec<ControlRegionWriter<'_>>,
) -> Result<Option<Arc<ValidatedControlBundle>>> {
    enter_control_cohort(reader, writers, CohortEntry::Restore)
}

/// Join the cohort's writer authority, as a handle attaching to a shared
/// runtime's storage does, possibly while other handles commit.
///
/// When every region's shared slot already holds authority restored in this
/// process, bound to that region and not quarantined, the new handle adopts
/// it: no image scan, no slot change, no wait for in-flight commits. A slot
/// lives as long as some handle of its backing, and every in-process change
/// to the authority goes through it, so it is current; live leases were
/// admitted under it. The handle's own stream map and revision come from its
/// open-time rebuild, and a later revision change sends it through the usual
/// alias refresh. Otherwise this is cold restoration. Both decisions are made
/// under the cohort's operation and slot locks, so a concurrent restoration
/// either completes first (and is adopted) or waits for this one.
pub(crate) fn join_control_cohort(
    reader: &GcPageReader,
    writers: Vec<ControlRegionWriter<'_>>,
) -> Result<Option<Arc<ValidatedControlBundle>>> {
    enter_control_cohort(reader, writers, CohortEntry::Join)
}

fn enter_control_cohort(
    reader: &GcPageReader,
    mut writers: Vec<ControlRegionWriter<'_>>,
    entry: CohortEntry,
) -> Result<Option<Arc<ValidatedControlBundle>>> {
    ensure!(
        reader.region_count()? as usize == writers.len() && !writers.is_empty(),
        "writer restoration requires complete mapped cohort"
    );
    let mut slots = Vec::new();
    let mut joined_scopes = Vec::new();
    for (region, writer) in writers.iter().enumerate() {
        let (slot, view) = match writer {
            ControlRegionWriter::File(native) => (native.raw_append_policy_slot()?.clone(), native.view()),
            ControlRegionWriter::Dax(native) => (native.raw_append_policy_slot()?.clone(), native.view()),
        };
        let incarnation = view.storage_incarnation()?;
        reader.with_region_view(region as u32, |actual| {
            ensure!(
                actual.storage_incarnation()? == incarnation
                    && actual
                        .mapped_region_source()
                        .context("recovery reader lacks backing")?
                        .storage_coordination_key()?
                        == slot.backing,
                "writer restoration reader/transport mismatch"
            );
            Ok(())
        })?;
        // The scope a restoration of this region binds: the scan derives the
        // same from the region's incarnation and index.
        joined_scopes.push(ControlScope {
            incarnation_high: incarnation.high,
            incarnation_low: incarnation.low,
            region: region as u32,
        });
        slots.push(slot);
    }
    let mut order = (0..slots.len()).collect::<Vec<_>>();
    order.sort_by(|&a, &b| slots[a].backing.cmp(&slots[b].backing));
    let operations = order
        .iter()
        .map(|&i| slots[i].native.operation_lock())
        .collect::<Result<Vec<_>>>()?;
    for (i, operation) in operations.iter().enumerate() {
        ensure!(
            operations[..i]
                .iter()
                .all(|other| !Arc::ptr_eq(other, operation)),
            "recovery cohort repeats an operation lock"
        );
    }
    let _operations = operations
        .iter()
        .map(|operation| {
            operation
                .lock()
                .map_err(|_| crate::format_err!("recovery operation lock poisoned"))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut states = order
        .iter()
        .map(|&i| slots[i].lock())
        .collect::<Result<Vec<_>>>()?;
    if entry == CohortEntry::Join
        && order.iter().zip(&states).all(|(&region, state)| {
            state.restored
                && !state.recovery_required
                && state.scope == Some(joined_scopes[region])
        })
    {
        let publisher = order.iter().position(|&region| region == 0).unwrap();
        return Ok(states[publisher]
            .policy
            .as_ref()
            .map(|policy| policy.selected.clone()));
    }
    let native_states = order
        .iter()
        .map(|&i| slots[i].native.check_unclaimed_exclusive())
        .collect::<Result<Vec<_>>>()?;
    for (state, native) in states.iter().zip(&native_states) {
        ensure!(
            !state.recovery_required
                && state.active_writers == 0
                && native.active_total() == 0
                && native.append_leases == 0,
            "cold writer restoration requires idle nonquarantined cohort"
        );
    }
    // Admission is closed and the cohort idle: the image is stable to scan.
    let mut scopes = Vec::new();
    for region in 0..writers.len() {
        let scope = reader.with_region_view(region as u32, |actual| {
            Ok(PhysicalInventory::scan(actual, region as u32)?.scope)
        })?;
        ensure!(
            scope == joined_scopes[region],
            "writer restoration reader/transport mismatch"
        );
        scopes.push(scope);
    }
    // Publisher zero is the production protocol. Serial values from different
    // publisher scopes are not globally comparable and cannot be guessed.
    for region in 1..reader.region_count()? {
        reader.with_region_view(region, |view| {
            let mut cursor = super::super::super::recovery::control::ControlSealCursor::default();
            while !cursor.step(view, region, 256)? {}
            ensure!(
                cursor.latest()?.is_none(),
                "unexpected control publisher in recovery cohort"
            );
            Ok(())
        })?;
    }
    let selected = ValidatedControlBundle::read_selected(reader, 0)?.map(Arc::new);
    if let Some(selected) = &selected {
        ensure!(
            selected.contract().regions == scopes,
            "selected control differs from mapped restoration cohort"
        );
    }
    let mut policies = Vec::new();
    let mut maps = Vec::new();
    let mut revisions = Vec::new();
    let mut unsealed_witnesses = Vec::new();
    for (position, &region) in order.iter().enumerate() {
        let state = &states[position];
        ensure!(
            state.scope.is_none_or(|scope| scope == scopes[region]),
            "recovery writer scope changed"
        );
        unsealed_witnesses.push(if SELECTED_IS_OFFSET && selected.is_none() && writers.len() == 1 {
            Some(reader.with_region_view(region as u32, |view| {
                UnsealedRecoveryWitness::capture(
                    view,
                    &slots[region].backing,
                    scopes[region],
                    state.revision,
                )
            })?)
        } else {
            None
        });
        match &selected {
            Some(selected) => {
                let unchanged = if let Some(old) = &state.policy {
                    ensure!(
                        old.selected.id().scope == selected.id().scope
                            && selected.id().serial >= old.selected.id().serial,
                        "recovered control authority regressed"
                    );
                    if old.selected.id() == selected.id() {
                        ensure!(
                            old.selected.envelope() == selected.envelope(),
                            "same recovered control identity has another closure"
                        );
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                let (policy, streams) = reader.with_region_view(region as u32, |actual| {
                    let policy = RegionAppendPolicy::derive(
                        slots[region].backing.clone(),
                        actual,
                        region as u32,
                        selected.clone(),
                    )?;
                    let streams = policy.refresh_states(actual)?;
                    Ok((policy, streams))
                })?;
                maps.push(streams);
                policies.push(Some(policy));
                revisions.push(if unchanged {
                    state.revision
                } else {
                    AppendPolicyRevision {
                        revision: state
                            .revision
                            .revision
                            .checked_add(1)
                            .context("recovery policy revision exhausted")?,
                        batch: Some(selected.id()),
                    }
                });
            }
            None => {
                ensure!(
                    state.policy.is_none() && state.revision.batch.is_none(),
                    "installed control authority is missing; unsealed fallback rejected"
                );
                // Fresh no-seal selection authenticates orphan maintenance
                // attempts as non-authority. It never ignores a bad newest seal.
                maps.push(reader.with_region_view(region as u32, |actual| {
                    unsealed_states(actual, region as u32)
                })?);
                policies.push(None);
                revisions.push(state.revision);
            }
        }
    }
    // Every read, allocation, identity and revision check precedes this point.
    for (position, &region) in order.iter().enumerate() {
        let state = &mut states[position];
        let revision = revisions[position];
        match &mut writers[region] {
            ControlRegionWriter::File(native) => {
                core::mem::swap(&mut native.streams, &mut maps[position]);
                native.append_policy_revision = revision;
            }
            ControlRegionWriter::Dax(native) => {
                core::mem::swap(&mut native.streams, &mut maps[position]);
                native.append_policy_revision = revision;
            }
        }
        core::mem::swap(&mut state.policy, &mut policies[position]);
        state.scope = Some(scopes[region]);
        state.revision = revision;
        state.authority_required = selected.is_some();
        state.unsealed_verified = selected.is_none();
        state.unsealed_recovery = unsealed_witnesses[position].take();
        state.restored = true;
    }
    drop(native_states);
    drop(states);
    Ok(selected)
}

fn unsealed_states(
    view: &BlockRegionBackendView<'_>,
    region: u32,
) -> Result<BTreeMap<u32, StreamState>> {
    let inventory = PhysicalInventory::scan(view, region)?;
    let mut states = BTreeMap::new();
    for (stream, physical) in inventory.streams {
        // Addressed PGC manifests/pages already permit obsolete PGC history
        // retirement before the first control seal. Their reader validates
        // the selected manifest and every required addressed page. This RAM
        // tail reconstruction grants no application/copy prefix permission.
        ensure!(
            stream == crate::runtime::transaction::PAGED_GC_STREAM
                || (physical.logs.first().is_none_or(|log| log.sequence == 0)
                    && physical
                        .logs
                        .windows(2)
                        .all(|p| p[0].sequence.checked_add(1) == Some(p[1].sequence))),
            "unsealed recovery log prefix is missing"
        );
        states.insert(
            stream,
            StreamState {
                next_log_block_seq: physical.next_log_sequence,
                current_log_block_start: physical.logs.last().map(|log| log.block),
                ..StreamState::default()
            },
        );
        for (tag, chunks, floor) in [
            (
                0x4000_0000,
                physical.object_chunks,
                physical.next_object_sequence,
            ),
            (
                crate::runtime::transaction::logging::IMAGE_LOG_STREAM_TAG,
                physical.undo_chunks,
                physical.next_undo_sequence,
            ),
        ] {
            states.insert(
                tag | stream,
                StreamState {
                    next_data_chunk_seq: floor,
                    current_data_chunk_start: chunks.last_key_value().map(|(_, (block, _))| *block),
                    ..StreamState::default()
                },
            );
        }
    }
    Ok(states)
}
