use super::super::ObjectTable;
use super::super::visibility::CommitTimestamp;
use super::coordinator::MvccGcBarrierEpoch;
use super::{
    MvccGcBarrierPermit, MvccGcMetadata, MvccRuntime, ObjectId, ObjectPayload, VersionChain,
};
use crate::prelude::*;
use alloc::collections::BTreeMap;
use core::ops::Bound::{Excluded, Unbounded};

const VERSION_TABLE_COUNT: usize = 6;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MvccPruneBudget {
    chains: usize,
}

impl MvccPruneBudget {
    pub(crate) const fn chains(chains: usize) -> Self {
        Self { chains }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct MvccPruneReport {
    pub(crate) scanned_chains: usize,
    pub(crate) removed_versions: usize,
    pub(crate) removed_chains: usize,
    pub(crate) scanned_by_table: [usize; VERSION_TABLE_COUNT],
}

#[derive(Debug, PartialEq)]
enum MvccExpectedObjectState {
    Present {
        object: ObjectId,
        payload: ObjectPayload,
    },
    Absent {
        object: ObjectId,
    },
    /// Undo: the home version store holds a version at least as new as the
    /// domain chain's, so the chain's value may be older than the current
    /// record (it was updated in place). The current value is the home's.
    InPlace { object: ObjectId },
}

#[derive(Debug)]
pub(crate) struct MvccRebasePlan {
    epoch: MvccGcBarrierEpoch,
    metadata: MvccGcMetadata,
    expected_objects: Vec<MvccExpectedObjectState>,
}

#[derive(Debug)]
pub(crate) struct ValidatedMvccRebasePlan {
    epoch: MvccGcBarrierEpoch,
    metadata: MvccGcMetadata,
    expected_objects: Vec<MvccExpectedObjectState>,
}

impl MvccRebasePlan {
    pub(crate) fn metadata(&self) -> MvccGcMetadata {
        self.metadata
    }

    pub(crate) fn validate_current_objects(
        self,
        objects: &mut ObjectTable,
    ) -> Result<ValidatedMvccRebasePlan> {
        validate_current_objects(objects, &self.expected_objects)?;
        Ok(ValidatedMvccRebasePlan {
            epoch: self.epoch,
            metadata: self.metadata,
            expected_objects: self.expected_objects,
        })
    }
}

impl MvccRuntime {
    /// Admit a persistent-GC call (`MvccCoordinator::begin_gc_admission`).
    /// A trace admission skips the rebase, so the history a rebase would
    /// collapse is kept for the open snapshots; its size is counted.
    pub(crate) fn begin_gc_admission(&self, allow_trace: bool) -> Result<super::MvccGcAdmission> {
        let admission = self.coordinator.begin_gc_admission(allow_trace)?;
        if matches!(admission, super::MvccGcAdmission::Trace(_)) {
            let in_place = self
                .in_place
                .get_store()
                .map_or(0, |store| store.snapshot().preimage_entries);
            let versions = u64::try_from(self.history_versions()?).unwrap_or(u64::MAX);
            self.coordinator
                .record_gc_versions_kept(versions.saturating_add(in_place))?;
        }
        Ok(admission)
    }

    /// Versions held by the domain chains beyond the newest of each chain:
    /// what a full rebase would drop.
    pub(crate) fn history_versions(&self) -> Result<usize> {
        let state = self.domains.lock()?;
        fn beyond_newest<K, T>(chains: &BTreeMap<K, VersionChain<T>>) -> usize {
            chains
                .values()
                .map(|chain| chain.len().saturating_sub(1))
                .sum()
        }
        Ok(beyond_newest(&state.memories.chains)
            + beyond_newest(&state.memory_sizes.chains)
            + beyond_newest(&state.globals.chains)
            + beyond_newest(&state.tables.chains)
            + beyond_newest(&state.table_sizes.chains)
            + beyond_newest(&state.objects.chains))
    }

    /// A reclaiming GC step collected `object` (step 7). No snapshot can
    /// read it (none is older than the cycle's E, and the object is garbage
    /// at E), so its domains chain goes: a later full rebase would otherwise
    /// expect a live slot for it. Its in-place store chain is pruned and
    /// released when collapsed; under delayed install its images were
    /// installed before reclamation (`TransactionState::prepare_gc_reclaim`).
    pub(crate) fn forget_collected_object(&self, object: ObjectId) -> Result<()> {
        let removed = {
            // The prune cursor names a key it continues after; a removed key
            // is fine (`next_chain_key` ranges past it).
            let mut state = self.domains.lock()?;
            state.objects.chains.remove(&object).is_some()
        };
        if let Some(store) = self.in_place.get_store() {
            if !<crate::runtime::transaction::version_store::SelectedVersionStore as crate::runtime::transaction::version_store::VersionStore>::CURRENT_IN_STORE {
                // Pre-images only: no sink is needed. An error leaves memory.
                let _ = store.advance_object(object);
            }
            store.release_collapsed_object(object);
        }
        if removed {
            self.coordinator.record_collected_history_dropped()?;
        }
        Ok(())
    }

    pub(crate) fn prune_versions(&self, budget: MvccPruneBudget) -> Result<MvccPruneReport> {
        let horizon = self.coordinator.pruning_horizon()?;
        self.prune_versions_at_horizon(horizon, budget)
    }

    fn prune_versions_at_horizon(
        &self,
        horizon: CommitTimestamp,
        budget: MvccPruneBudget,
    ) -> Result<MvccPruneReport> {
        let mut state = self.domains.lock()?;
        let mut report = MvccPruneReport::default();
        // Pruning at one horizon is idempotent, so a second visit to the same
        // chain within this call cannot remove anything. Stop visiting a table
        // once every chain it held at entry has been seen; the budget is then
        // spent only on first visits, in the same rotation as before.
        let lengths = [
            state.memories.chains.len(),
            state.memory_sizes.chains.len(),
            state.globals.chains.len(),
            state.tables.chains.len(),
            state.table_sizes.chains.len(),
            state.objects.chains.len(),
        ];
        let mut visits = [0usize; VERSION_TABLE_COUNT];
        for _ in 0..budget.chains {
            let mut scanned = false;
            for _ in 0..VERSION_TABLE_COUNT {
                let table = state.next_prune_table;
                state.next_prune_table = (state.next_prune_table + 1) % VERSION_TABLE_COUNT;
                if visits[table] >= lengths[table] {
                    continue;
                }
                let outcome = match table {
                    0 => {
                        let table = &mut state.memories;
                        prune_one_typed_chain(&mut table.chains, &mut table.prune_cursor, horizon)
                    }
                    1 => {
                        let table = &mut state.memory_sizes;
                        prune_one_typed_chain(&mut table.chains, &mut table.prune_cursor, horizon)
                    }
                    2 => {
                        let table = &mut state.globals;
                        prune_one_typed_chain(&mut table.chains, &mut table.prune_cursor, horizon)
                    }
                    3 => {
                        let table = &mut state.tables;
                        prune_one_typed_chain(&mut table.chains, &mut table.prune_cursor, horizon)
                    }
                    4 => {
                        let table = &mut state.table_sizes;
                        prune_one_typed_chain(&mut table.chains, &mut table.prune_cursor, horizon)
                    }
                    5 => {
                        let table = &mut state.objects;
                        prune_one_typed_chain(&mut table.chains, &mut table.prune_cursor, horizon)
                    }
                    _ => unreachable!(),
                };
                let Some((removed_versions, removed_chain)) = outcome else {
                    continue;
                };
                report.scanned_chains += 1;
                report.removed_versions += removed_versions;
                report.removed_chains += usize::from(removed_chain);
                report.scanned_by_table[table] += 1;
                visits[table] += 1;
                scanned = true;
                break;
            }
            if !scanned {
                break;
            }
        }
        Ok(report)
    }

    pub(crate) fn prepare_full_rebase(
        &self,
        permit: &MvccGcBarrierPermit,
    ) -> Result<MvccRebasePlan> {
        self.coordinator.with_gc_barrier(permit, |metadata, epoch| {
            #[cfg(test)]
            self.run_gc_rebase_before_domains_hook_for_test()?;
            let state = self.domains.lock()?;
            // An object the home version store holds a newer (or equal)
            // version of: its current record is that version, not the
            // domains' value. Without an attached store no object is.
            let in_place = |object: ObjectId, newest: Option<CommitTimestamp>| {
                self.in_place.latest_committed_stamp(object).is_some_and(|stamp| {
                    newest.is_none_or(|newest| stamp >= newest)
                })
            };
            Ok(MvccRebasePlan {
                epoch,
                metadata,
                expected_objects: validate_rebase_state(&state, in_place)?,
            })
        })
    }

    pub(crate) fn complete_full_rebase(
        &self,
        permit: &MvccGcBarrierPermit,
        validated: ValidatedMvccRebasePlan,
    ) -> Result<MvccGcMetadata> {
        let ValidatedMvccRebasePlan {
            epoch,
            metadata: expected_metadata,
            expected_objects,
        } = validated;
        let (domains, metadata) =
            self.coordinator
                .complete_gc_rebase(permit, &epoch, expected_metadata, |_| {
                    #[cfg(test)]
                    self.run_gc_rebase_before_domains_hook_for_test()?;
                    let mut state = self.domains.lock()?;
                    validate_rebase_state_matches(&state, &expected_objects)?;
                    state.memories.chains.clear();
                    state.memories.prune_cursor = None;
                    state.memory_sizes.chains.clear();
                    state.memory_sizes.prune_cursor = None;
                    state.globals.chains.clear();
                    state.globals.prune_cursor = None;
                    state.tables.chains.clear();
                    state.tables.prune_cursor = None;
                    state.table_sizes.chains.clear();
                    state.table_sizes.prune_cursor = None;
                    state.objects.chains.clear();
                    state.objects.prune_cursor = None;
                    state.next_prune_table = 0;
                    Ok(state)
                })?;
        drop(domains);
        Ok(metadata)
    }

    #[cfg(test)]
    pub(crate) fn prune_horizon_for_test(&self) -> Result<CommitTimestamp> {
        self.coordinator.pruning_horizon()
    }

    #[cfg(test)]
    pub(crate) fn prune_versions_at_horizon_for_test(
        &self,
        horizon: CommitTimestamp,
        budget: MvccPruneBudget,
    ) -> Result<MvccPruneReport> {
        self.prune_versions_at_horizon(horizon, budget)
    }

    #[cfg(test)]
    pub(crate) fn prune_versions_for_test(
        &self,
        budget: MvccPruneBudget,
    ) -> Result<MvccPruneReport> {
        self.prune_versions(budget)
    }

    #[cfg(test)]
    pub(crate) fn total_version_chain_count_for_test(&self) -> Result<usize> {
        let state = self.domains.lock()?;
        Ok(state.memories.chains.len()
            + state.memory_sizes.chains.len()
            + state.globals.chains.len()
            + state.tables.chains.len()
            + state.table_sizes.chains.len()
            + state.objects.chains.len())
    }

    #[cfg(test)]
    pub(crate) fn prune_cursor_state_for_test(
        &self,
    ) -> Result<(usize, [Option<usize>; VERSION_TABLE_COUNT])> {
        let state = self.domains.lock()?;
        Ok((
            state.next_prune_table,
            [
                state.memories.prune_cursor.map(|_| 0),
                state.memory_sizes.prune_cursor.map(|_| 1),
                state.globals.prune_cursor.map(|_| 2),
                state.tables.prune_cursor.map(|_| 3),
                state.table_sizes.prune_cursor.map(|_| 4),
                state.objects.prune_cursor.map(|_| 5),
            ],
        ))
    }

    #[cfg(test)]
    pub(crate) fn coordinator_metadata_for_test(&self) -> Result<MvccGcMetadata> {
        self.coordinator.metadata()
    }

    #[cfg(test)]
    pub(crate) fn set_gc_rebase_before_domains_hook_for_test(
        &self,
        hook: Option<alloc::sync::Arc<super::domains::MvccCommitTestHook>>,
    ) -> Result<()> {
        *self
            .gc_rebase_before_domains
            .lock()
            .map_err(|_| crate::format_err!("MVCC GC rebase test hook lock is poisoned"))? = hook;
        Ok(())
    }

    #[cfg(test)]
    fn run_gc_rebase_before_domains_hook_for_test(&self) -> Result<()> {
        let hook = self
            .gc_rebase_before_domains
            .lock()
            .map_err(|_| crate::format_err!("MVCC GC rebase test hook lock is poisoned"))?
            .clone();
        if let Some(hook) = hook {
            hook.wait()?;
        }
        Ok(())
    }
}

fn validate_rebase_state(
    state: &super::domains::MvccDomainState,
    in_place: impl Fn(ObjectId, Option<CommitTimestamp>) -> bool,
) -> Result<Vec<MvccExpectedObjectState>> {
    validate_committed_chains(&state.memories.chains, "tmemory")?;
    validate_committed_chains(&state.memory_sizes.chains, "tmemory size")?;
    validate_committed_chains(&state.globals.chains, "global")?;
    validate_committed_chains(&state.tables.chains, "table")?;
    validate_committed_chains(&state.table_sizes.chains, "table size")?;

    let mut expected_objects = Vec::with_capacity(state.objects.chains.len());
    for (&object, chain) in &state.objects.chains {
        ensure!(
            !chain.has_pending_version(),
            "MVCC object chain has a pending version during GC rebase"
        );
        if in_place(object, chain.newest_committed_timestamp()) {
            expected_objects.push(MvccExpectedObjectState::InPlace { object });
            continue;
        }
        match chain.newest_committed_value() {
            Some(payload) => expected_objects.push(MvccExpectedObjectState::Present {
                object,
                payload: (**payload).clone(),
            }),
            None => expected_objects.push(MvccExpectedObjectState::Absent { object }),
        }
    }
    Ok(expected_objects)
}

fn validate_current_objects(
    objects: &mut ObjectTable,
    expected_objects: &[MvccExpectedObjectState],
) -> Result<()> {
    for expected in expected_objects {
        match expected {
            MvccExpectedObjectState::Present { object, payload } => {
                let current = objects.current_payload_snapshot(*object)?;
                ensure!(
                    current.is_some() && objects.is_persistent(*object)?,
                    "MVCC GC rebase expected a live persistent object slot: {object:?}"
                );
                #[cfg(feature = "transaction-address-offset")]
                if objects.persistent_record_source(*object)?.is_some() {
                    // Only the pre-promotion volatile history can remain here;
                    // persistent versions use the physical chain. The barrier
                    // has excluded every old snapshot before dropping it.
                    continue;
                }
                ensure!(
                    current.as_ref() == Some(payload),
                    "MVCC GC rebase current object payload does not match the newest committed \
                     version: {object:?}"
                );
            }
            MvccExpectedObjectState::Absent { object } => {
                ensure!(
                    objects.current_payload_snapshot(*object)?.is_none(),
                    "MVCC GC rebase expected the current object slot to be absent: {object:?}"
                );
            }
            MvccExpectedObjectState::InPlace { object } => {
                ensure!(
                    objects.current_payload_snapshot(*object)?.is_some()
                        && objects.is_persistent(*object)?,
                    "MVCC GC rebase expected a live persistent in-place object: {object:?}"
                );
            }
        }
    }
    Ok(())
}

fn validate_rebase_state_matches(
    state: &super::domains::MvccDomainState,
    expected_objects: &[MvccExpectedObjectState],
) -> Result<()> {
    validate_committed_chains(&state.memories.chains, "tmemory")?;
    validate_committed_chains(&state.memory_sizes.chains, "tmemory size")?;
    validate_committed_chains(&state.globals.chains, "global")?;
    validate_committed_chains(&state.tables.chains, "table")?;
    validate_committed_chains(&state.table_sizes.chains, "table size")?;
    ensure!(
        state.objects.chains.len() == expected_objects.len(),
        "MVCC object version state changed after object validation"
    );
    for ((&object, chain), expected) in state.objects.chains.iter().zip(expected_objects) {
        ensure!(
            !chain.has_pending_version(),
            "MVCC object chain has a pending version during GC rebase"
        );
        let matches = match (chain.newest_committed_value(), expected) {
            (
                Some(payload),
                MvccExpectedObjectState::Present {
                    object: expected_object,
                    payload: expected_payload,
                },
            ) => object == *expected_object && payload.as_ref() == expected_payload,
            (
                None,
                MvccExpectedObjectState::Absent {
                    object: expected_object,
                },
            ) => object == *expected_object,
            (
                _,
                MvccExpectedObjectState::InPlace {
                    object: expected_object,
                },
            ) => object == *expected_object,
            _ => false,
        };
        ensure!(
            matches,
            "MVCC object version state changed after object validation"
        );
    }
    Ok(())
}

fn validate_committed_chains<K, T>(
    chains: &BTreeMap<K, VersionChain<T>>,
    description: &str,
) -> Result<()> {
    for chain in chains.values() {
        ensure!(
            !chain.has_pending_version(),
            "MVCC {description} chain has a pending version during GC rebase"
        );
        ensure!(
            chain.newest_committed_value().is_some(),
            "MVCC {description} chain has no committed value during GC rebase"
        );
    }
    Ok(())
}

fn prune_one_typed_chain<K, T>(
    chains: &mut BTreeMap<K, VersionChain<T>>,
    cursor: &mut Option<K>,
    horizon: CommitTimestamp,
) -> Option<(usize, bool)>
where
    K: Copy + Ord,
{
    let key = next_chain_key(chains, *cursor)?;
    *cursor = Some(key);
    let removed_versions = chains.get_mut(&key).unwrap().prune_for_horizon(horizon);
    let removed_chain = chains.get(&key).unwrap().is_empty();
    if removed_chain {
        chains.remove(&key);
    }
    Some((removed_versions, removed_chain))
}

fn next_chain_key<K, T>(chains: &BTreeMap<K, T>, cursor: Option<K>) -> Option<K>
where
    K: Copy + Ord,
{
    cursor
        .and_then(|cursor| {
            chains
                .range((Excluded(cursor), Unbounded))
                .next()
                .map(|(key, _)| *key)
        })
        .or_else(|| chains.keys().next().copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_table_cursor_selects_successors_inserted_on_either_side_then_wraps() {
        let mut chains = BTreeMap::from([(10_u32, ()), (30, ())]);

        assert_eq!(next_chain_key(&chains, None), Some(10));
        assert_eq!(next_chain_key(&chains, Some(10)), Some(30));

        chains.insert(20, ());
        assert_eq!(next_chain_key(&chains, Some(10)), Some(20));

        chains.insert(5, ());
        assert_eq!(next_chain_key(&chains, Some(20)), Some(30));
        assert_eq!(next_chain_key(&chains, Some(30)), Some(5));
    }

    #[test]
    fn per_table_cursor_uses_removed_key_as_successor_boundary() {
        let mut chains = BTreeMap::from([(5_u32, ()), (20, ()), (30, ())]);
        chains.remove(&20);

        assert_eq!(next_chain_key(&chains, Some(20)), Some(30));

        chains.remove(&30);
        assert_eq!(next_chain_key(&chains, Some(30)), Some(5));
    }
}
