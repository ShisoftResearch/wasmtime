use super::super::object_value::{ObjectRead, ObjectReadResult};
use super::super::visibility::CommitTimestamp;
use super::{CommitRecord, CommitState, MvccCoordinator, PendingCommitRegistration, VersionChain};
use crate::prelude::*;
use crate::runtime::transaction::{
    GlobalSnapshot, GranuleId, ObjectId, ObjectPayload, TMEMORY_GRANULE_SIZE, TableGranuleSnapshot,
};
#[cfg(test)]
use alloc::collections::VecDeque;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
#[cfg(test)]
use std::sync::Condvar;
#[cfg(test)]
use std::sync::atomic::AtomicU64;
use std::sync::{Mutex, MutexGuard};
#[cfg(test)]
use std::time::Duration;

#[path = "recovered_install.rs"]
mod recovered_install;

use crate::runtime::transaction::home_versions::{HomeLoc, SelectedHomeStore, InstallGroup};

#[path = "in_place.rs"]
mod in_place;

/// One object an MVCC commit registers in the home version store
/// ([`MvccPrepareGuard::register_in_place_homes`]).
#[derive(Clone, Debug)]
pub(crate) struct InPlaceRegistration {
    pub(crate) id: ObjectId,
    pub(crate) home: HomeLoc,
    /// In place: the record the home holds now (Undo) or will hold (Redo).
    /// Out of place: the object's current record.
    pub(crate) image: Arc<[u8]>,
    /// The commit publishes the object as a new record.
    pub(crate) out_of_place: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PreparedValue<T> {
    pub(crate) predecessor: T,
    pub(crate) value: T,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PreparedObjectValue {
    pub(crate) predecessor: Option<ObjectPayload>,
    pub(crate) value: ObjectPayload,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PreparedDomainValues {
    pub(crate) memories: BTreeMap<GranuleId, PreparedValue<Vec<u8>>>,
    pub(crate) memory_sizes: BTreeMap<GranuleId, PreparedValue<u64>>,
    pub(crate) globals: BTreeMap<GranuleId, PreparedValue<GlobalSnapshot>>,
    pub(crate) tables: BTreeMap<GranuleId, PreparedValue<TableGranuleSnapshot>>,
    pub(crate) table_sizes: BTreeMap<GranuleId, PreparedValue<u64>>,
    pub(crate) objects: BTreeMap<ObjectId, PreparedObjectValue>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct InstalledDomainKeys {
    pub(crate) memories: BTreeSet<GranuleId>,
    pub(crate) memory_sizes: BTreeSet<GranuleId>,
    pub(crate) globals: BTreeSet<GranuleId>,
    pub(crate) tables: BTreeSet<GranuleId>,
    pub(crate) table_sizes: BTreeSet<GranuleId>,
    pub(crate) objects: BTreeSet<ObjectId>,
}

#[derive(Debug)]
pub(super) struct VersionTable<T> {
    pub(super) chains: BTreeMap<GranuleId, VersionChain<T>>,
    pub(super) prune_cursor: Option<GranuleId>,
}

impl<T> Default for VersionTable<T> {
    fn default() -> Self {
        Self {
            chains: BTreeMap::new(),
            prune_cursor: None,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct ObjectVersionTable {
    pub(super) chains: BTreeMap<ObjectId, VersionChain<Arc<ObjectPayload>>>,
    pub(super) prune_cursor: Option<ObjectId>,
}

#[derive(Debug)]
pub(crate) enum TableObjectSelection<T> {
    Version(Arc<ObjectPayload>),
    Missing,
    Current(T),
}

/// The version chains of one domains shard: the six typed tables, each
/// holding the chains of the keys that hash to this shard.
#[derive(Debug, Default)]
pub(super) struct MvccDomainState {
    pub(super) memories: VersionTable<Vec<u8>>,
    pub(super) memory_sizes: VersionTable<u64>,
    pub(super) globals: VersionTable<GlobalSnapshot>,
    pub(super) tables: VersionTable<TableGranuleSnapshot>,
    pub(super) table_sizes: VersionTable<u64>,
    pub(super) objects: ObjectVersionTable,
    pub(super) next_prune_table: usize,
    /// Chains of this shard still to visit in the current pruning pass
    /// (`MvccRuntime::prune_versions`); the pass moves to the next shard at 0.
    pub(super) prune_pass_left: usize,
}

impl MvccDomainState {
    pub(super) fn chain_count(&self) -> usize {
        self.memories.chains.len()
            + self.memory_sizes.chains.len()
            + self.globals.chains.len()
            + self.tables.chains.len()
            + self.table_sizes.chains.len()
            + self.objects.chains.len()
    }
}

/// Number of domains shards, a power of two: a key's shard is the top bits
/// of its granule hash, the same hash the certification latches shard by.
pub(super) const DOMAIN_SHARDS: usize = 64;

pub(super) fn shard_of_granule(granule: &GranuleId) -> usize {
    (crate::runtime::transaction::concurrency::granule_hash(granule)
        >> (64 - DOMAIN_SHARDS.trailing_zeros())) as usize
}

/// An object's chain lives in the shard of its `GranuleId::Object`, so the
/// certification lookup by granule and the object paths by id agree.
pub(super) fn shard_of_object(object: ObjectId) -> usize {
    shard_of_granule(&GranuleId::Object { object_id: object })
}

/// The domains shards one prepare locks, as a bit set (`DOMAIN_SHARDS` = 64).
/// `MvccPrepareGuard` takes them in ascending order, the one order every
/// multi-shard holder uses (`tests/transaction_gc_tla/mvcc_domain_shards`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct DomainShardSet(u64);

const _: () = assert!(DOMAIN_SHARDS == u64::BITS as usize);

impl DomainShardSet {
    pub(crate) const ALL: Self = Self(u64::MAX);

    pub(crate) fn insert_granule(&mut self, granule: &GranuleId) {
        self.0 |= 1 << shard_of_granule(granule);
    }

    pub(crate) fn insert_object(&mut self, object: ObjectId) {
        self.0 |= 1 << shard_of_object(object);
    }

    /// The shards of every key in `values`.
    pub(crate) fn of_values(values: &PreparedDomainValues) -> Self {
        let mut set = Self::default();
        for granule in values
            .memories
            .keys()
            .chain(values.memory_sizes.keys())
            .chain(values.globals.keys())
            .chain(values.tables.keys())
            .chain(values.table_sizes.keys())
        {
            set.insert_granule(granule);
        }
        for object in values.objects.keys() {
            set.insert_object(*object);
        }
        set
    }

    /// Ascending.
    fn iter(self) -> impl Iterator<Item = usize> {
        (0..DOMAIN_SHARDS).filter(move |shard| self.0 & (1 << shard) != 0)
    }
}

/// One shard's mutex and a lock-free hint of its chain count, kept on its own
/// cache lines so committers on different shards do not share a line.
#[derive(Debug, Default)]
#[repr(align(128))]
struct DomainShard {
    state: Mutex<MvccDomainState>,
    /// `chain_count()` as of the last unlock; pruning skips shards at 0
    /// without locking them. A stale value only delays a prune.
    chains: core::sync::atomic::AtomicUsize,
}

/// A locked domains shard; unlocking republishes its chain-count hint.
#[derive(Debug)]
pub(super) struct DomainShardGuard<'a> {
    state: MutexGuard<'a, MvccDomainState>,
    chains: &'a core::sync::atomic::AtomicUsize,
}

impl core::ops::Deref for DomainShardGuard<'_> {
    type Target = MvccDomainState;
    fn deref(&self) -> &MvccDomainState {
        &self.state
    }
}

impl core::ops::DerefMut for DomainShardGuard<'_> {
    fn deref_mut(&mut self) -> &mut MvccDomainState {
        &mut self.state
    }
}

impl Drop for DomainShardGuard<'_> {
    fn drop(&mut self) {
        self.chains.store(
            self.state.chain_count(),
            core::sync::atomic::Ordering::Relaxed,
        );
    }
}

/// The MVCC version chains, sharded by key. Every operation on one key holds
/// that key's shard alone; an operation on several keys (a commit's prepare,
/// the full rebase, recovery, the extern-bridge scan) holds their shards,
/// taken in ascending order. Lock order: coordinator, then domains shards in
/// ascending order, then home version store shards; nothing that holds a
/// store shard waits for a domains shard. One region-wide mutex serialised
/// every committer's prepare, reads, certification lookups and prunes, also
/// on disjoint keys; see `docs/shisoft/2026-11-28-mvcc-domains.md`.
#[derive(Debug)]
pub(super) struct MvccDomains {
    shards: Box<[DomainShard]>,
    /// The shard the next prune starts at (`MvccRuntime::prune_versions`).
    prune_shard: core::sync::atomic::AtomicUsize,
}

impl Default for MvccDomains {
    fn default() -> Self {
        Self {
            shards: (0..DOMAIN_SHARDS).map(|_| DomainShard::default()).collect(),
            prune_shard: core::sync::atomic::AtomicUsize::new(0),
        }
    }
}

/// Runtime-local MVCC visibility state.
#[derive(Debug, Default)]
pub(crate) struct MvccRuntime {
    pub(super) coordinator: MvccCoordinator,
    pub(super) domains: MvccDomains,
    /// The region's home version store, attached once by the region runtime
    /// when it serves snapshots (`SNAPSHOT_PINS_VERSION_STORE`). It holds the
    /// versions of objects updated in place; see `in_place` below. Empty in
    /// every other build, where it answers `Unowned`.
    pub(super) in_place: in_place::InPlaceStore,
    #[cfg(test)]
    commit_hooks: Mutex<MvccCommitHooks>,
    #[cfg(test)]
    last_commit: Mutex<Option<Arc<CommitRecord>>>,
    #[cfg(test)]
    commit_fault: Mutex<VecDeque<MvccCommitFaultPoint>>,
    #[cfg(test)]
    pub(super) gc_rebase_before_domains: Mutex<Option<Arc<MvccCommitTestHook>>>,
    #[cfg(test)]
    pub(super) opportunistically_pruned_versions: AtomicU64,
}

impl MvccRuntime {
    /// Keep this Store's wrappers in current visible heads while quiescent.
    /// Older versions cannot be observed by a future snapshot. Foreign bridges are never looked up in this Store's registry.
    #[cfg(feature = "transaction-address-offset")]
    pub(crate) fn owned_extern_bridges(
        &self,
        owner: crate::store::StoreId,
    ) -> Result<Option<BTreeSet<u32>>> {
        use crate::runtime::transaction::direct_address::DirectRef;
        use crate::runtime::transaction::{NativeExternRoot, TableElementSnapshot};
        fn keep(
            root: NativeExternRoot,
            owner: crate::store::StoreId,
            live: &mut BTreeSet<u32>,
        ) -> Result<()> {
            if root.owner != owner {
                return Ok(());
            }
            let DirectRef::Extern(handle) = DirectRef::decode(root.bridge)? else {
                bail!("native extern root locator is not an extern bridge");
            };
            live.insert(handle);
            Ok(())
        }
        self.coordinator.with_quiescent_observation(|timestamp| {
            let shards = self.domains.lock_all()?;
            let mut live = BTreeSet::new();
            for value in shards
                .iter()
                .flat_map(|state| state.globals.chains.values())
                .filter_map(|chain| chain.read_visible(timestamp))
            {
                match *value {
                    GlobalSnapshot::RootedExtern { wrapper, .. }
                    | GlobalSnapshot::ExternalizedObjectRoot { wrapper, .. } => {
                        keep(wrapper, owner, &mut live)?
                    }
                    _ => {}
                }
            }
            for snapshot in shards
                .iter()
                .flat_map(|state| state.tables.chains.values())
                .filter_map(|chain| chain.read_visible(timestamp))
            {
                for value in snapshot.elements() {
                    match *value {
                        TableElementSnapshot::RootedExtern { wrapper, .. }
                        | TableElementSnapshot::ExternalizedObjectRoot { wrapper, .. } => {
                            keep(wrapper, owner, &mut live)?
                        }
                        _ => {}
                    }
                }
            }
            Ok(live)
        })
    }

    pub(crate) fn begin_pending_commit(
        &self,
    ) -> Result<(Arc<CommitRecord>, PendingCommitRegistration)> {
        let commit = Arc::new(CommitRecord::pending());
        let pending = self.coordinator.register_pending_commit(commit.clone())?;
        #[cfg(test)]
        {
            *self
                .last_commit
                .lock()
                .map_err(|_| crate::format_err!("MVCC last-commit test lock is poisoned"))? =
                Some(commit.clone());
        }
        Ok((commit, pending))
    }

    pub(crate) fn remove_aborted_commit_versions(&self, commit: &Arc<CommitRecord>) -> Result<()> {
        ensure!(
            matches!(commit.state(), CommitState::Aborted),
            "MVCC version removal requires an aborted commit record"
        );
        // The record is aborted, so its versions are invisible: each shard
        // is cleaned under its own lock, one at a time.
        self.domains.for_each_shard(|state| {
            remove_commit_from_shard(state, commit);
            Ok(())
        })
    }

    #[cfg(test)]
    pub(crate) fn total_version_count_for_test(&self) -> Result<usize> {
        let mut total = 0;
        self.domains.for_each_shard(|state| {
            total += shard_version_count(state);
            Ok(())
        })?;
        Ok(total)
    }
}

#[cfg(test)]
fn shard_version_count(state: &MvccDomainState) -> usize {
    {
        state
            .memories
            .chains
            .values()
            .map(VersionChain::version_count)
            .sum::<usize>()
            + state
                .memory_sizes
                .chains
                .values()
                .map(VersionChain::version_count)
                .sum::<usize>()
            + state
                .globals
                .chains
                .values()
                .map(VersionChain::version_count)
                .sum::<usize>()
            + state
                .tables
                .chains
                .values()
                .map(VersionChain::version_count)
                .sum::<usize>()
            + state
                .table_sizes
                .chains
                .values()
                .map(VersionChain::version_count)
                .sum::<usize>()
            + state
                .objects
                .chains
                .values()
                .map(VersionChain::version_count)
                .sum::<usize>()
    }
}

impl MvccRuntime {
    #[cfg(test)]
    pub(crate) fn last_commit_for_test(&self) -> Result<Option<Arc<CommitRecord>>> {
        Ok(self
            .last_commit
            .lock()
            .map_err(|_| crate::format_err!("MVCC last-commit test lock is poisoned"))?
            .clone())
    }

    #[cfg(test)]
    pub(crate) fn fail_commit_once_for_test(&self, point: MvccCommitFaultPoint) -> Result<()> {
        self.commit_fault
            .lock()
            .map_err(|_| crate::format_err!("MVCC commit fault lock is poisoned"))?
            .push_back(point);
        Ok(())
    }

    /// Run `observer` at every commit fault point a commit reaches, before
    /// any queued fault fires there (for example, to copy the durable files
    /// as a crash image of that instant).
    #[cfg(test)]
    pub(crate) fn set_commit_fault_observer_for_test(
        &self,
        observer: Option<Arc<dyn Fn(MvccCommitFaultPoint) + Send + Sync>>,
    ) -> Result<()> {
        self.commit_hooks
            .lock()
            .map_err(|_| crate::format_err!("MVCC commit test hook lock is poisoned"))?
            .fault_observer = observer.map(MvccCommitFaultObserver);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn inject_commit_fault_for_test(&self, point: MvccCommitFaultPoint) -> Result<()> {
        let observer = self
            .commit_hooks
            .lock()
            .map_err(|_| crate::format_err!("MVCC commit test hook lock is poisoned"))?
            .fault_observer
            .clone();
        if let Some(observer) = observer {
            (observer.0)(point);
        }
        let mut fault = self
            .commit_fault
            .lock()
            .map_err(|_| crate::format_err!("MVCC commit fault lock is poisoned"))?;
        if fault.front().copied() == Some(point) {
            fault.pop_front();
            bail!("injected MVCC commit fault at {point:?}");
        }
        Ok(())
    }

    /// A prepare over every domains shard (tests and the exclusive recovery
    /// install, where nothing runs concurrently).
    pub(crate) fn begin_prepare(&self, commit: Arc<CommitRecord>) -> Result<MvccPrepareGuard<'_>> {
        self.begin_prepare_in(commit, DomainShardSet::ALL)
    }

    /// A prepare holding the shards of `shards`, locked in ascending order
    /// for the guard's lifetime. A key outside `shards` is refused, so the
    /// set must name every key the commit appends or registers
    /// (`DomainShardSet::of_values`, plus its in-place homes).
    pub(crate) fn begin_prepare_in(
        &self,
        commit: Arc<CommitRecord>,
        shards: DomainShardSet,
    ) -> Result<MvccPrepareGuard<'_>> {
        ensure!(
            matches!(commit.state(), CommitState::Pending),
            "MVCC preparation requires a pending commit record"
        );
        let baseline_timestamp = self.coordinator.baseline_timestamp()?;
        let baseline_commit = Arc::new(CommitRecord::committed_for_baseline(baseline_timestamp)?);
        Ok(MvccPrepareGuard {
            shards: self.domains.lock_set(shards)?,
            runtime: self,
            commit,
            baseline_commit,
            values: PreparedDomainValues::default(),
        })
    }

    #[cfg(test)]
    pub(crate) fn set_commit_hooks_for_test(
        &self,
        before_publish: Option<Arc<MvccCommitTestHook>>,
        after_publish: Option<Arc<MvccCommitTestHook>>,
        inside_install: Option<Arc<MvccCommitTestHook>>,
    ) -> Result<()> {
        let mut hooks = self
            .commit_hooks
            .lock()
            .map_err(|_| crate::format_err!("MVCC commit test hook lock is poisoned"))?;
        hooks.before_publish = before_publish;
        hooks.after_publish = after_publish;
        hooks.inside_install = inside_install;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn set_predecessor_collected_hook_for_test(
        &self,
        hook: Option<Arc<MvccCommitTestHook>>,
    ) -> Result<()> {
        self.commit_hooks
            .lock()
            .map_err(|_| crate::format_err!("MVCC commit test hook lock is poisoned"))?
            .predecessor_collected = hook;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn set_benchmark_rollback_hook_for_test(
        &self,
        hook: Option<Arc<MvccCommitTestHook>>,
    ) -> Result<()> {
        self.commit_hooks
            .lock()
            .map_err(|_| crate::format_err!("MVCC commit test hook lock is poisoned"))?
            .benchmark_rollback = hook;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn run_before_publish_hook_for_test(&self) -> Result<()> {
        self.commit_hook_for_test(|hooks| hooks.before_publish.clone())
    }

    #[cfg(test)]
    pub(crate) fn run_after_publish_hook_for_test(&self) -> Result<()> {
        self.commit_hook_for_test(|hooks| hooks.after_publish.clone())
    }

    #[cfg(test)]
    pub(crate) fn run_inside_install_hook_for_test(&self) -> Result<()> {
        self.commit_hook_for_test(|hooks| hooks.inside_install.clone())
    }

    #[cfg(test)]
    pub(crate) fn run_predecessor_collected_hook_for_test(&self) -> Result<()> {
        self.commit_hook_for_test(|hooks| hooks.predecessor_collected.clone())
    }

    #[cfg(test)]
    pub(crate) fn run_benchmark_rollback_hook_for_test(&self) -> Result<()> {
        self.commit_hook_for_test(|hooks| hooks.benchmark_rollback.clone())
    }

    #[cfg(test)]
    fn commit_hook_for_test(
        &self,
        select: impl FnOnce(&MvccCommitHooks) -> Option<Arc<MvccCommitTestHook>>,
    ) -> Result<()> {
        let hooks = self
            .commit_hooks
            .lock()
            .map_err(|_| crate::format_err!("MVCC commit test hook lock is poisoned"))?;
        let hook = select(&hooks);
        drop(hooks);
        if let Some(hook) = hook {
            hook.wait()?;
        }
        Ok(())
    }

    pub(crate) fn read_memory(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: impl FnOnce() -> Result<Vec<u8>>,
    ) -> Result<Vec<u8>> {
        ensure_memory_granule(granule)?;
        let state = self.domains.lock_granule(&granule)?;
        let value = read_typed(&state.memories, snapshot, granule, current)?;
        validate_memory_payload(&value)?;
        Ok(value)
    }

    pub(crate) fn read_memory_size(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: impl FnOnce() -> Result<u64>,
    ) -> Result<u64> {
        ensure_memory_size_granule(granule)?;
        let state = self.domains.lock_granule(&granule)?;
        read_typed(&state.memory_sizes, snapshot, granule, current)
    }

    pub(crate) fn read_global(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: impl FnOnce() -> Result<GlobalSnapshot>,
    ) -> Result<GlobalSnapshot> {
        ensure_global_granule(granule)?;
        let state = self.domains.lock_granule(&granule)?;
        read_typed(&state.globals, snapshot, granule, current)
    }

    pub(crate) fn read_table(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: impl FnOnce() -> Result<TableGranuleSnapshot>,
    ) -> Result<TableGranuleSnapshot> {
        ensure_table_granule(granule)?;
        let state = self.domains.lock_granule(&granule)?;
        read_typed(&state.tables, snapshot, granule, current)
    }

    pub(crate) fn read_table_size(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: impl FnOnce() -> Result<u64>,
    ) -> Result<u64> {
        ensure_table_size_granule(granule)?;
        let state = self.domains.lock_granule(&granule)?;
        read_typed(&state.table_sizes, snapshot, granule, current)
    }

    #[cfg(test)]
    pub(crate) fn read_object(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        current: impl FnOnce() -> Result<Option<ObjectPayload>>,
    ) -> Result<Option<ObjectPayload>> {
        self.read_object_request(snapshot, object, ObjectRead::Payload, || {
            current().map(|payload| payload.map(ObjectReadResult::Payload))
        })?
        .map(ObjectReadResult::into_payload)
        .transpose()
    }

    pub(crate) fn read_object_request(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        request: ObjectRead,
        current: impl FnOnce() -> Result<Option<ObjectReadResult>>,
    ) -> Result<Option<ObjectReadResult>> {
        let state = self.domains.lock_object(object)?;
        match self.in_place.select(&state, snapshot, object)? {
            in_place::Selection::Unowned | in_place::Selection::Domains => {}
            in_place::Selection::Bytes(bytes) => {
                return in_place::decode(&bytes)
                    .and_then(|payload| request.project(&payload))
                    .map(Some);
            }
            in_place::Selection::Home => return current(),
            in_place::Selection::Missing => return Ok(None),
        }
        match state.objects.chains.get(&object) {
            // A present chain with no visible version stays missing; do not use
            // a newer current heap body as a fallback for an old snapshot.
            Some(chain) => chain
                .read_visible(snapshot)
                .map(|payload| request.project(payload))
                .transpose(),
            None => current(),
        }
    }

    /// [`crate::runtime::transaction::visibility::Visibility::read_object_history`]:
    /// the domains chain only.
    pub(crate) fn read_object_history(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        request: ObjectRead,
    ) -> Result<Option<ObjectReadResult>> {
        let state = self.domains.lock_object(object)?;
        state
            .objects
            .chains
            .get(&object)
            .and_then(|chain| chain.read_visible(snapshot))
            .map(|payload| request.project(payload))
            .transpose()
    }

    /// [`crate::runtime::transaction::visibility::Visibility::read_home_version`]:
    /// the store only, never the domains (whose RAM history of the object
    /// ends before its home record), under the object's domains shard, which
    /// its in-place registration holds.
    pub(crate) fn read_home_version<T>(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        image: impl FnOnce(&[u8]) -> Result<T>,
        current: impl FnOnce() -> Result<T>,
    ) -> Result<Option<T>> {
        use crate::runtime::transaction::home_versions::StoreVisible;
        use crate::runtime::transaction::version_store::{SelectedVersionStore, VersionStore};
        let _state = self.domains.lock_object(object)?;
        let Some(store) = self.in_place.get_store() else {
            return current().map(Some);
        };
        let visible =
            <SelectedVersionStore as VersionStore>::snapshot_visible(store, object, snapshot)
                .map_err(|error| crate::format_err!("home version store read failed: {error}"))?;
        match visible {
            StoreVisible::NoChain | StoreVisible::Home { .. } => current().map(Some),
            StoreVisible::NotVisible => Ok(None),
            StoreVisible::Bytes { bytes, .. } => {
                store.note_snapshot_read_from_store();
                image(&bytes).map(Some)
            }
        }
    }

    /// Keep absent-chain selection and the current-record capture under the
    /// object's domains shard. A concurrent publication cannot slip between
    /// them: its prepare appends the chain under the same shard before the
    /// current record changes.
    pub(crate) fn select_object_for_table<T>(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        current: impl FnOnce() -> Result<T>,
    ) -> Result<TableObjectSelection<T>> {
        let state = self.domains.lock_object(object)?;
        match self.in_place.select(&state, snapshot, object)? {
            in_place::Selection::Unowned | in_place::Selection::Domains => {}
            in_place::Selection::Bytes(bytes) => {
                return Ok(TableObjectSelection::Version(Arc::new(in_place::decode(
                    &bytes,
                )?)));
            }
            in_place::Selection::Home => return Ok(TableObjectSelection::Current(current()?)),
            in_place::Selection::Missing => return Ok(TableObjectSelection::Missing),
        }
        Ok(match state.objects.chains.get(&object) {
            Some(chain) => match chain.read_visible(snapshot) {
                Some(payload) => TableObjectSelection::Version(payload.clone()),
                None => TableObjectSelection::Missing,
            },
            None => TableObjectSelection::Current(current()?),
        })
    }

    pub(crate) fn latest_committed_timestamp(&self, granule: GranuleId) -> Result<CommitTimestamp> {
        let baseline = self.coordinator.baseline_timestamp()?;
        let timestamp = self.domains.latest_committed_timestamp(granule, baseline)?;
        // An object updated in place has its newer stamps in the home version
        // store, which keeps the chain resident for this (R6).
        if let GranuleId::Object { object_id } = granule {
            if let Some(stamp) = self.in_place_latest(object_id) {
                return Ok(timestamp.max(stamp));
            }
        }
        Ok(timestamp)
    }

    /// The newest committed stamp the in-place home version store holds for
    /// `object`, `None` when it has no chain or no store is attached. It
    /// counts committed images that are not installed yet (delayed install).
    fn in_place_latest(&self, object: ObjectId) -> Option<CommitTimestamp> {
        self.in_place.latest_committed_stamp(object)
    }

    #[cfg(test)]
    pub(crate) fn commit_lifecycle_counts_for_test(&self) -> Result<(usize, usize, usize)> {
        self.coordinator.commit_lifecycle_counts_for_test()
    }

    #[cfg(test)]
    pub(crate) fn newest_commit_record_for_granule_for_test(
        &self,
        granule: GranuleId,
    ) -> Result<Option<Arc<CommitRecord>>> {
        let state = self.domains.lock_granule(&granule)?;
        let record = match granule {
            GranuleId::TMemory { .. } => state
                .memories
                .chains
                .get(&granule)
                .and_then(VersionChain::newest_commit_record),
            GranuleId::TMemorySize { .. } => state
                .memory_sizes
                .chains
                .get(&granule)
                .and_then(VersionChain::newest_commit_record),
            GranuleId::TGlobal { .. } => state
                .globals
                .chains
                .get(&granule)
                .and_then(VersionChain::newest_commit_record),
            GranuleId::TTable { .. } => state
                .tables
                .chains
                .get(&granule)
                .and_then(VersionChain::newest_commit_record),
            GranuleId::TTableSize { .. } => state
                .table_sizes
                .chains
                .get(&granule)
                .and_then(VersionChain::newest_commit_record),
            GranuleId::TData { .. }
            | GranuleId::TElem { .. }
            | GranuleId::Object { .. }
            | GranuleId::VolatileObject { .. } => None,
        }
        .cloned();
        Ok(record)
    }

    #[cfg(test)]
    pub(crate) fn granule_version_count_for_test(&self, granule: GranuleId) -> Result<usize> {
        let state = self.domains.lock_granule(&granule)?;
        let count = match granule {
            GranuleId::TMemory { .. } => state
                .memories
                .chains
                .get(&granule)
                .map(VersionChain::version_count),
            GranuleId::TMemorySize { .. } => state
                .memory_sizes
                .chains
                .get(&granule)
                .map(VersionChain::version_count),
            GranuleId::TGlobal { .. } => state
                .globals
                .chains
                .get(&granule)
                .map(VersionChain::version_count),
            GranuleId::TTable { .. } => state
                .tables
                .chains
                .get(&granule)
                .map(VersionChain::version_count),
            GranuleId::TTableSize { .. } => state
                .table_sizes
                .chains
                .get(&granule)
                .map(VersionChain::version_count),
            GranuleId::TData { .. }
            | GranuleId::TElem { .. }
            | GranuleId::Object { .. }
            | GranuleId::VolatileObject { .. } => None,
        }
        .unwrap_or_default();
        Ok(count)
    }

    #[cfg(test)]
    pub(crate) fn abort_prepared_object_promotions_for_test(
        &self,
        commit: &Arc<CommitRecord>,
    ) -> Result<usize> {
        let mut shards = self.domains.lock_all()?;
        ensure!(
            matches!(commit.state(), CommitState::Pending),
            "prepared promoted object commit record is not pending"
        );
        let promoted_objects = shards
            .iter()
            .flat_map(|state| state.objects.chains.iter())
            .filter_map(|(object, chain)| {
                (chain.version_count() == 1
                    && chain
                        .newest_commit_record()
                        .is_some_and(|pending| Arc::ptr_eq(pending, commit)))
                .then_some(*object)
            })
            .collect::<Vec<_>>();
        ensure!(
            !promoted_objects.is_empty(),
            "prepared promoted object commit record has no pending-only MVCC chains"
        );
        commit.abort()?;
        for object in &promoted_objects {
            ensure!(
                shards[shard_of_object(*object)]
                    .objects
                    .chains
                    .remove(object)
                    .is_some(),
                "prepared promoted object chain disappeared"
            );
        }
        Ok(promoted_objects.len())
    }

    #[cfg(test)]
    pub(crate) fn object_newest_commit_record_for_test(
        &self,
        object: ObjectId,
    ) -> Result<Option<Arc<CommitRecord>>> {
        Ok(self
            .domains
            .lock_object(object)?
            .objects
            .chains
            .get(&object)
            .and_then(VersionChain::newest_commit_record)
            .cloned())
    }

    #[cfg(test)]
    pub(crate) fn object_chain_count_for_test(&self) -> Result<usize> {
        let mut count = 0;
        self.domains.for_each_shard(|state| {
            count += state.objects.chains.len();
            Ok(())
        })?;
        Ok(count)
    }

    #[cfg(test)]
    pub(crate) fn object_version_count_for_test(&self, object: ObjectId) -> Result<usize> {
        Ok(self
            .domains
            .lock_object(object)?
            .objects
            .chains
            .get(&object)
            .map(VersionChain::version_count)
            .unwrap_or_default())
    }
}

fn remove_commit_from_typed_table<T>(table: &mut VersionTable<T>, commit: &Arc<CommitRecord>) {
    table.chains.retain(|_, chain| {
        chain.remove_newest_for_commit(commit);
        !chain.is_empty()
    });
}

/// Remove `commit`'s newest versions from every chain of one shard.
fn remove_commit_from_shard(state: &mut MvccDomainState, commit: &Arc<CommitRecord>) {
    remove_commit_from_typed_table(&mut state.memories, commit);
    remove_commit_from_typed_table(&mut state.memory_sizes, commit);
    remove_commit_from_typed_table(&mut state.globals, commit);
    remove_commit_from_typed_table(&mut state.tables, commit);
    remove_commit_from_typed_table(&mut state.table_sizes, commit);
    state.objects.chains.retain(|_, chain| {
        chain.remove_newest_for_commit(commit);
        !chain.is_empty()
    });
}

#[cfg(test)]
#[derive(Debug, Default)]
struct MvccCommitHooks {
    before_publish: Option<Arc<MvccCommitTestHook>>,
    after_publish: Option<Arc<MvccCommitTestHook>>,
    inside_install: Option<Arc<MvccCommitTestHook>>,
    predecessor_collected: Option<Arc<MvccCommitTestHook>>,
    benchmark_rollback: Option<Arc<MvccCommitTestHook>>,
    fault_observer: Option<MvccCommitFaultObserver>,
}

#[cfg(test)]
#[derive(Clone)]
struct MvccCommitFaultObserver(Arc<dyn Fn(MvccCommitFaultPoint) + Send + Sync>);

#[cfg(test)]
impl core::fmt::Debug for MvccCommitFaultObserver {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("MvccCommitFaultObserver")
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MvccCommitFaultPoint {
    AfterCertification,
    AfterPreparation,
    AfterMemoryInstall,
    AfterMemorySizeInstall,
    AfterGlobalInstall,
    AfterTableInstall,
    AfterTableSizeInstall,
    AfterObjectInstall,
    AfterDurablePublication,
    AfterDurableLp,
    /// Homes written after the commit point (Redo): after each linear-memory
    /// home install, before the commit record is stamped.
    AfterCommittedMemoryInstall,
    BeforeMappedObjectInstall,
    /// Undo: every object undo image is logged, no home is written yet.
    AfterHomeImageLogged,
    /// Undo: after each in-place home write, before the commit point.
    AfterHomeInstall,
    DuringRootApply,
    BeforeRecordPublication,
    AfterRecordTransition,
    DuringCleanup,
    DuringRollback,
}

#[cfg(test)]
#[derive(Debug)]
pub(crate) struct MvccCommitTestHook {
    expected: usize,
    participant_timeout: Duration,
    state: Mutex<MvccCommitTestHookState>,
    changed: Condvar,
}

#[cfg(test)]
#[derive(Debug, Default)]
struct MvccCommitTestHookState {
    reached: usize,
    released: bool,
}

#[cfg(test)]
impl MvccCommitTestHook {
    /// A participant waits for the test's release while the other
    /// participants, each running its own commit, reach the hook; under heavy
    /// load that can take seconds. The shared test-gate bound only turns a
    /// hang into an error. Tests that exercise the timeout pass their own.
    pub(crate) fn new(participants: usize) -> Self {
        Self::new_with_timeout_for_test(
            participants,
            super::super::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT,
        )
    }

    pub(crate) fn new_with_timeout_for_test(
        participants: usize,
        participant_timeout: Duration,
    ) -> Self {
        Self {
            expected: participants,
            participant_timeout,
            state: Mutex::new(MvccCommitTestHookState::default()),
            changed: Condvar::new(),
        }
    }

    pub(crate) fn wait(&self) -> Result<()> {
        let state = self
            .state
            .lock()
            .map_err(|_| crate::format_err!("MVCC commit test hook lock is poisoned"))?;
        let mut state = state;
        state.reached += 1;
        self.changed.notify_all();
        let (state, _) = self
            .changed
            .wait_timeout_while(state, self.participant_timeout, |state| !state.released)
            .map_err(|_| crate::format_err!("MVCC commit test hook lock is poisoned"))?;
        ensure!(
            state.released,
            "timed out waiting for MVCC commit test hook release"
        );
        Ok(())
    }

    pub(crate) fn wait_until_reached(&self, timeout: std::time::Duration) -> bool {
        let state = self.state.lock().unwrap();
        self.changed
            .wait_timeout_while(state, timeout, |state| state.reached < self.expected)
            .unwrap()
            .0
            .reached
            >= self.expected
    }

    pub(crate) fn release(&self) {
        let mut state = self.state.lock().unwrap();
        state.released = true;
        self.changed.notify_all();
    }
}

impl MvccDomains {
    #[track_caller]
    pub(super) fn lock_shard(&self, shard: usize) -> Result<DomainShardGuard<'_>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new(
            crate::runtime::vm::block_region::wait_timer::site(
                "w_mvcc_domains",
                core::panic::Location::caller(),
            ),
        );
        let shard = &self.shards[shard];
        Ok(DomainShardGuard {
            state: shard
                .state
                .lock()
                .map_err(|_| crate::format_err!("MVCC domain lock is poisoned"))?,
            chains: &shard.chains,
        })
    }

    /// `None` when another thread holds the shard (opportunistic pruning).
    pub(super) fn try_lock_shard(&self, shard: usize) -> Result<Option<DomainShardGuard<'_>>> {
        let shard = &self.shards[shard];
        let state = match shard.state.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                bail!("MVCC domain lock is poisoned")
            }
        };
        Ok(Some(DomainShardGuard {
            state,
            chains: &shard.chains,
        }))
    }

    #[track_caller]
    pub(super) fn lock_granule(&self, granule: &GranuleId) -> Result<DomainShardGuard<'_>> {
        self.lock_shard(shard_of_granule(granule))
    }

    #[track_caller]
    pub(super) fn lock_object(&self, object: ObjectId) -> Result<DomainShardGuard<'_>> {
        self.lock_shard(shard_of_object(object))
    }

    /// The shards of `set`, locked in ascending order, with their indices.
    #[track_caller]
    pub(super) fn lock_set(
        &self,
        set: DomainShardSet,
    ) -> Result<Vec<(usize, DomainShardGuard<'_>)>> {
        set.iter()
            .map(|shard| Ok((shard, self.lock_shard(shard)?)))
            .collect()
    }

    /// Every shard, in ascending order (rebase, recovery, whole-state scans).
    #[track_caller]
    pub(super) fn lock_all(&self) -> Result<Vec<DomainShardGuard<'_>>> {
        (0..DOMAIN_SHARDS).map(|shard| self.lock_shard(shard)).collect()
    }

    /// The shards' lock-free chain-count hints.
    pub(super) fn chain_hint(&self, shard: usize) -> usize {
        self.shards[shard]
            .chains
            .load(core::sync::atomic::Ordering::Relaxed)
    }

    pub(super) fn prune_shard(&self) -> &core::sync::atomic::AtomicUsize {
        &self.prune_shard
    }

    /// Run `visit` on each shard in turn, one locked at a time.
    pub(super) fn for_each_shard(
        &self,
        mut visit: impl FnMut(&mut MvccDomainState) -> Result<()>,
    ) -> Result<()> {
        for shard in 0..DOMAIN_SHARDS {
            let mut state = self.lock_shard(shard)?;
            visit(&mut state)?;
        }
        Ok(())
    }

    fn latest_committed_timestamp(
        &self,
        granule: GranuleId,
        baseline: CommitTimestamp,
    ) -> Result<CommitTimestamp> {
        let state = self.lock_granule(&granule)?;
        let timestamp = match granule {
            GranuleId::TMemory { .. } => newest_timestamp(&state.memories, granule),
            GranuleId::TMemorySize { .. } => newest_timestamp(&state.memory_sizes, granule),
            GranuleId::TGlobal { .. } => newest_timestamp(&state.globals, granule),
            GranuleId::TTable { .. } => newest_timestamp(&state.tables, granule),
            GranuleId::TTableSize { .. } => newest_timestamp(&state.table_sizes, granule),
            GranuleId::TData { .. } | GranuleId::TElem { .. } => None,
            GranuleId::Object { object_id } => state
                .objects
                .chains
                .get(&object_id)
                .and_then(VersionChain::newest_committed_timestamp),
            GranuleId::VolatileObject { .. } => None,
        };
        Ok(timestamp.unwrap_or(baseline))
    }
}

fn newest_timestamp<T>(table: &VersionTable<T>, granule: GranuleId) -> Option<CommitTimestamp> {
    table
        .chains
        .get(&granule)
        .and_then(VersionChain::newest_committed_timestamp)
}

fn read_typed<T: Clone>(
    table: &VersionTable<T>,
    snapshot: CommitTimestamp,
    granule: GranuleId,
    current: impl FnOnce() -> Result<T>,
) -> Result<T> {
    match table.chains.get(&granule) {
        Some(chain) => chain
            .read_visible(snapshot)
            .cloned()
            .ok_or_else(|| crate::format_err!("MVCC chain has no visible value")),
        None => current(),
    }
}

/// Holds the domains shards of one commit's keys (ascending, all at once)
/// across its pending appends and in-place registrations. A reader or
/// certification lookup of one of those keys waits for the whole window, as
/// it did under the single domains mutex; keys in other shards do not.
#[derive(Debug)]
pub(crate) struct MvccPrepareGuard<'a> {
    /// Locked shards with their indices, ascending.
    shards: Vec<(usize, DomainShardGuard<'a>)>,
    /// For the in-place version store's stamps (`MvccRuntime::in_place_latest`).
    runtime: &'a MvccRuntime,
    commit: Arc<CommitRecord>,
    baseline_commit: Arc<CommitRecord>,
    values: PreparedDomainValues,
}

/// The held shard `shard`, or an error: a key outside the prepare's shard set
/// would be appended without excluding its readers
/// (`mvcc_domain_shards/bad_missing_shard`).
fn held_shard<'s, 'a>(
    shards: &'s mut [(usize, DomainShardGuard<'a>)],
    shard: usize,
) -> Result<&'s mut MvccDomainState> {
    match shards.binary_search_by_key(&shard, |(index, _)| *index) {
        Ok(position) => Ok(&mut shards[position].1),
        Err(_) => bail!("MVCC prepare does not hold domains shard {shard}"),
    }
}

impl MvccPrepareGuard<'_> {
    #[cfg(test)]
    pub(crate) fn values(&self) -> &PreparedDomainValues {
        &self.values
    }

    /// The held shard of `granule` (tests inspect the chains through it).
    #[cfg(test)]
    fn shard_state_for_test(&mut self, granule: GranuleId) -> &MvccDomainState {
        held_shard(&mut self.shards, shard_of_granule(&granule)).unwrap()
    }

    pub(crate) fn into_values(self) -> PreparedDomainValues {
        self.values
    }

    /// Appends an already-materialized commit batch while holding only the
    /// MVCC domains shards of its keys. Every fallback closure below moves an owned
    /// predecessor and therefore cannot perform storage or mapping I/O.
    pub(crate) fn append_prepared_values(&mut self, values: PreparedDomainValues) -> Result<()> {
        ensure!(
            self.values.memories.is_empty()
                && self.values.memory_sizes.is_empty()
                && self.values.globals.is_empty()
                && self.values.tables.is_empty()
                && self.values.table_sizes.is_empty()
                && self.values.objects.is_empty(),
            "MVCC prepared batch was appended more than once"
        );
        let PreparedDomainValues {
            memories,
            memory_sizes,
            globals,
            tables,
            table_sizes,
            objects,
        } = values;

        let result = (|| {
            for (granule, PreparedValue { predecessor, value }) in memories {
                self.prepare_memory(granule, move || Ok(predecessor), value)?;
            }
            for (granule, PreparedValue { predecessor, value }) in memory_sizes {
                self.prepare_memory_size(granule, move || Ok(predecessor), value)?;
            }
            for (granule, PreparedValue { predecessor, value }) in globals {
                self.prepare_global(granule, move || Ok(predecessor), value)?;
            }
            for (granule, PreparedValue { predecessor, value }) in tables {
                self.prepare_table(granule, move || Ok(predecessor), value)?;
            }
            for (granule, PreparedValue { predecessor, value }) in table_sizes {
                self.prepare_table_size(granule, move || Ok(predecessor), value)?;
            }
            for (object, PreparedObjectValue { predecessor, value }) in objects {
                self.prepare_object(object, move || Ok(predecessor), value)?;
            }
            Ok(())
        })();
        if result.is_err() {
            self.discard_commit_versions();
        }
        result
    }

    /// Remove every version this commit appended under this guard.
    fn discard_commit_versions(&mut self) {
        for (_, state) in self.shards.iter_mut() {
            remove_commit_from_shard(state, &self.commit);
        }
        self.values = PreparedDomainValues::default();
    }

    /// The committed record that stamps a new object chain's baseline entry
    /// (the current record): the coordinator baseline, or the in-place store's
    /// newest stamp for the object if that is newer. The current record holds
    /// that newer version, so stamping it with the older baseline would let a
    /// snapshot between the two read it ahead of the store's older entry
    /// (finding 2 of `InPlaceMvcc.tla`, `FixDomainBaseline`; the mirror of the
    /// store's own baseline rule in `register_pre_image_at`).
    fn object_baseline(&self, object: ObjectId) -> Result<Arc<CommitRecord>> {
        let baseline = match self.baseline_commit.state() {
            CommitState::Committed(timestamp) => timestamp,
            CommitState::Pending | CommitState::Aborted => {
                bail!("MVCC baseline commit record is not committed")
            }
        };
        Ok(match self.runtime.in_place_latest(object) {
            Some(stamp) if stamp > baseline => {
                Arc::new(CommitRecord::committed_for_baseline(stamp)?)
            }
            _ => self.baseline_commit.clone(),
        })
    }

    /// In the same domains-shard window that appended this commit's pending
    /// versions (the guard holds every object's shard), register every object the commit writes in place, and every
    /// object with a store chain that the commit publishes out of place, in
    /// the home version store:
    ///
    /// - in place: Undo registers the pre-image (`(commit, InHome)` over
    ///   `Bytes(before)`), Redo the pending after-image
    ///   (`(commit, Bytes(after))`, installed after the commit point, the
    ///   transaction's `group` retired when its images are);
    /// - out of place: registered like an in-place write, so the store head
    ///   is always the object's newest version (findings 1 and 3 of
    ///   `InPlaceMvcc.tla`, `FixRegisterOop`; under Redo the object's newest
    ///   committed `InHome` entry is the one frozen, rule 3 of the 6b notes).
    ///
    /// A new chain's base entry is stamped with the object's newest committed
    /// stamp from every source (the domains chain, the store, the coordinator
    /// baseline), so a snapshot older than that version finds no version in
    /// the store (rule 2).
    ///
    /// Readers hold the object's domains shard across their store lookup and
    /// home read, and every registration of the object happens here under
    /// that shard, so no home
    /// write can start between a reader's lookup and its read of an `InHome`
    /// version (the writer registers first and writes the home only after
    /// this guard is dropped; Redo writes it only at an install, under the
    /// shard write lock).
    ///
    /// On failure nothing this commit registered or appended stays behind.
    pub(crate) fn register_in_place_homes(
        &mut self,
        store: &SelectedHomeStore,
        homes: &[InPlaceRegistration],
        group: Option<&Arc<InstallGroup>>,
    ) -> Result<()> {
        let baseline = match self.baseline_commit.state() {
            CommitState::Committed(timestamp) => timestamp,
            CommitState::Pending | CommitState::Aborted => {
                bail!("MVCC baseline commit record is not committed")
            }
        };
        let result = (|| -> Result<usize> {
            let mut registered = 0;
            for home in homes {
                let object = home.id;
                let state = match held_shard(&mut self.shards, shard_of_object(object)) {
                    Ok(state) => state,
                    Err(error) => {
                        Self::abort_registered(store, &self.commit, &homes[..registered]);
                        return Err(error);
                    }
                };
                let predecessor = state
                    .objects
                    .chains
                    .get(&object)
                    .and_then(VersionChain::newest_committed_timestamp)
                    .into_iter()
                    .chain(store.latest_committed_stamp(object))
                    .fold(baseline, CommitTimestamp::max);
                let outcome = if home.out_of_place {
                    store.register_out_of_place_at(
                        &self.commit,
                        object,
                        home.home,
                        home.image.clone(),
                        predecessor,
                    )
                } else {
                    store.register_in_place_at(
                        &self.commit,
                        object,
                        home.home,
                        home.image.clone(),
                        group.cloned(),
                        predecessor,
                    )
                };
                if let Err(error) = outcome {
                    Self::abort_registered(store, &self.commit, &homes[..registered]);
                    bail!("in-place home registration refused: {error}");
                }
                registered += 1;
            }
            Ok(registered)
        })();
        match result {
            Ok(_) => Ok(()),
            Err(error) => {
                self.discard_commit_versions();
                Err(error)
            }
        }
    }

    /// Undo the store registrations of `registered`, newest first.
    fn abort_registered(
        store: &SelectedHomeStore,
        commit: &Arc<CommitRecord>,
        registered: &[InPlaceRegistration],
    ) {
        for home in registered.iter().rev() {
            let aborted = if home.out_of_place {
                store.abort_out_of_place(commit, home.id)
            } else {
                store.abort_in_place(commit, home.id)
            };
            debug_assert!(aborted.is_ok(), "an entry this commit registered did not abort");
        }
    }

    pub(crate) fn prepare_memory(
        &mut self,
        granule: GranuleId,
        current: impl FnOnce() -> Result<Vec<u8>>,
        value: Vec<u8>,
    ) -> Result<()> {
        ensure_memory_granule(granule)?;
        validate_memory_payload(&value)?;
        ensure!(
            !self.values.memories.contains_key(&granule),
            "memory granule was prepared more than once"
        );
        let predecessor = prepare_typed(
            &mut held_shard(&mut self.shards, shard_of_granule(&granule))?.memories,
            granule,
            current,
            value.clone(),
            &self.commit,
            &self.baseline_commit,
            validate_memory_payload,
        )?;
        self.values
            .memories
            .insert(granule, PreparedValue { predecessor, value });
        Ok(())
    }

    pub(crate) fn prepare_memory_size(
        &mut self,
        granule: GranuleId,
        current: impl FnOnce() -> Result<u64>,
        value: u64,
    ) -> Result<()> {
        ensure_memory_size_granule(granule)?;
        ensure!(
            !self.values.memory_sizes.contains_key(&granule),
            "memory size was prepared more than once"
        );
        let predecessor = prepare_typed(
            &mut held_shard(&mut self.shards, shard_of_granule(&granule))?.memory_sizes,
            granule,
            current,
            value,
            &self.commit,
            &self.baseline_commit,
            |_| Ok(()),
        )?;
        self.values
            .memory_sizes
            .insert(granule, PreparedValue { predecessor, value });
        Ok(())
    }

    pub(crate) fn prepare_global(
        &mut self,
        granule: GranuleId,
        current: impl FnOnce() -> Result<GlobalSnapshot>,
        value: GlobalSnapshot,
    ) -> Result<()> {
        ensure_global_granule(granule)?;
        ensure!(
            !self.values.globals.contains_key(&granule),
            "global was prepared more than once"
        );
        validate_global_snapshot(&value)?;
        let predecessor = prepare_typed(
            &mut held_shard(&mut self.shards, shard_of_granule(&granule))?.globals,
            granule,
            current,
            value,
            &self.commit,
            &self.baseline_commit,
            validate_global_snapshot,
        )?;
        self.values
            .globals
            .insert(granule, PreparedValue { predecessor, value });
        Ok(())
    }

    pub(crate) fn prepare_table(
        &mut self,
        granule: GranuleId,
        current: impl FnOnce() -> Result<TableGranuleSnapshot>,
        value: TableGranuleSnapshot,
    ) -> Result<()> {
        ensure_table_granule(granule)?;
        ensure!(
            !self.values.tables.contains_key(&granule),
            "table granule was prepared more than once"
        );
        validate_table_snapshot(&value)?;
        let predecessor = prepare_typed(
            &mut held_shard(&mut self.shards, shard_of_granule(&granule))?.tables,
            granule,
            current,
            value.clone(),
            &self.commit,
            &self.baseline_commit,
            validate_table_snapshot,
        )?;
        self.values
            .tables
            .insert(granule, PreparedValue { predecessor, value });
        Ok(())
    }

    pub(crate) fn prepare_table_size(
        &mut self,
        granule: GranuleId,
        current: impl FnOnce() -> Result<u64>,
        value: u64,
    ) -> Result<()> {
        ensure_table_size_granule(granule)?;
        ensure!(
            !self.values.table_sizes.contains_key(&granule),
            "table size was prepared more than once"
        );
        let predecessor = prepare_typed(
            &mut held_shard(&mut self.shards, shard_of_granule(&granule))?.table_sizes,
            granule,
            current,
            value,
            &self.commit,
            &self.baseline_commit,
            |_| Ok(()),
        )?;
        self.values
            .table_sizes
            .insert(granule, PreparedValue { predecessor, value });
        Ok(())
    }

    pub(crate) fn prepare_object(
        &mut self,
        object: ObjectId,
        current: impl FnOnce() -> Result<Option<ObjectPayload>>,
        value: ObjectPayload,
    ) -> Result<()> {
        ensure!(
            !self.values.objects.contains_key(&object),
            "object was prepared more than once"
        );
        let shard = shard_of_object(object);
        let existing = held_shard(&mut self.shards, shard)?
            .objects
            .chains
            .get(&object)
            .map(|chain| chain.committed_predecessor().map(|value| (**value).clone()));
        let predecessor = match existing {
            Some(predecessor) => predecessor,
            None => {
                let predecessor = current()?;
                let chain = match predecessor.clone() {
                    Some(value) => {
                        VersionChain::new_baseline(self.object_baseline(object)?, Arc::new(value))?
                    }
                    None => VersionChain::new_pending(),
                };
                held_shard(&mut self.shards, shard)?
                    .objects
                    .chains
                    .insert(object, chain);
                predecessor
            }
        };
        held_shard(&mut self.shards, shard)?
            .objects
            .chains
            .get_mut(&object)
            .unwrap()
            .push_newest(self.commit.clone(), Arc::new(value.clone()));
        self.values
            .objects
            .insert(object, PreparedObjectValue { predecessor, value });
        Ok(())
    }
}

fn prepare_typed<T: Clone>(
    table: &mut VersionTable<T>,
    granule: GranuleId,
    current: impl FnOnce() -> Result<T>,
    value: T,
    commit: &Arc<CommitRecord>,
    baseline_commit: &Arc<CommitRecord>,
    validate: impl FnOnce(&T) -> Result<()>,
) -> Result<T> {
    let predecessor = match table.chains.get_mut(&granule) {
        Some(chain) => chain
            .committed_predecessor()
            .cloned()
            .ok_or_else(|| crate::format_err!("MVCC chain has no committed predecessor"))?,
        None => {
            let predecessor = current()?;
            validate(&predecessor)?;
            table.chains.insert(
                granule,
                VersionChain::new_baseline(baseline_commit.clone(), predecessor.clone())?,
            );
            predecessor
        }
    };
    table
        .chains
        .get_mut(&granule)
        .unwrap()
        .push_newest(commit.clone(), value);
    Ok(predecessor)
}

/// An MVCC snapshot keeps identities, not words that a commit may rewrite.
/// Where words name persistent objects by location
/// (`RefWord::NAMES_PERSISTENT`, offsets), every object word, persistent or
/// volatile, is a physical alias that promotion and relocation rewrite, so an
/// object snapshot must hold the `ObjectId`. Where words tag Store extern
/// bridges (`RefWord::TAGS_EXTERN_BRIDGE`), a bridge word is Store-local, so
/// an extern snapshot must hold the durable identity. An object-table word is
/// an identity name and passes both.
fn validate_transaction_snapshot_word(raw: wasmtime_environ::TransactionRefBits) -> Result<()> {
    use crate::runtime::transaction::{
        RefClass, RefWord, ReferenceAddressing, SelectedAddressing, SelectedRef,
    };
    let physical = <SelectedRef as RefWord>::NAMES_PERSISTENT;
    let bridges = <SelectedRef as RefWord>::TAGS_EXTERN_BRIDGE;
    if physical || bridges {
        let class = SelectedAddressing::classify_ref(SelectedRef::from_bits(raw))?;
        ensure!(
            !(physical && matches!(class, RefClass::Persistent | RefClass::Volatile(_))),
            "MVCC transaction object snapshot must retain ObjectId, not a physical reference"
        );
        ensure!(
            !(bridges && matches!(class, RefClass::Extern(_))),
            "MVCC external snapshot must retain durable identity, not a Store-local bridge"
        );
    }
    Ok(())
}

fn validate_global_snapshot(value: &GlobalSnapshot) -> Result<()> {
    match *value {
        GlobalSnapshot::RootedExtern {
            inner: Some(raw), ..
        } => validate_transaction_snapshot_word(raw),
        GlobalSnapshot::TxnRef(raw) | GlobalSnapshot::ExternalizedRef { inner: raw, .. } => {
            validate_transaction_snapshot_word(raw)
        }
        _ => Ok(()),
    }
}

fn validate_table_snapshot(value: &TableGranuleSnapshot) -> Result<()> {
    for element in value.elements() {
        match *element {
            crate::runtime::transaction::TableElementSnapshot::TxnRef(raw) => {
                validate_transaction_snapshot_word(raw)?
            }
            crate::runtime::transaction::TableElementSnapshot::RootedExtern {
                inner: Some(raw),
                ..
            } => validate_transaction_snapshot_word(raw)?,
            _ => {}
        }
    }
    Ok(())
}

fn validate_memory_payload(value: &Vec<u8>) -> Result<()> {
    ensure!(
        value.len() <= TMEMORY_GRANULE_SIZE,
        "memory granule payload exceeds {} bytes",
        TMEMORY_GRANULE_SIZE
    );
    Ok(())
}

fn ensure_memory_granule(granule: GranuleId) -> Result<()> {
    ensure!(
        matches!(granule, GranuleId::TMemory { .. }),
        "expected a tmemory granule"
    );
    Ok(())
}

fn ensure_memory_size_granule(granule: GranuleId) -> Result<()> {
    ensure!(
        matches!(granule, GranuleId::TMemorySize { .. }),
        "expected a tmemory-size granule"
    );
    Ok(())
}

fn ensure_global_granule(granule: GranuleId) -> Result<()> {
    ensure!(
        matches!(granule, GranuleId::TGlobal { .. }),
        "expected a tglobal granule"
    );
    Ok(())
}

fn ensure_table_granule(granule: GranuleId) -> Result<()> {
    ensure!(
        matches!(granule, GranuleId::TTable { .. }),
        "expected a ttable granule"
    );
    Ok(())
}

fn ensure_table_size_granule(granule: GranuleId) -> Result<()> {
    ensure!(
        matches!(granule, GranuleId::TTableSize { .. }),
        "expected a ttable-size granule"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::transaction::granule::TTABLE_GRANULE_SIZE;
    use crate::runtime::transaction::{
        GranuleId, ObjectId, ObjectPayload, ObjectValue, TMEMORY_GRANULE_SIZE,
        TableElementSnapshot, TableGranuleSnapshot,
    };
    use alloc::sync::Arc;
    use std::sync::mpsc;
    use std::sync::{Barrier, Mutex};
    use std::time::Duration;

    fn memory_granule() -> GranuleId {
        GranuleId::TMemory {
            instance: Some(1),
            memory_index: 2,
            granule_index: 3,
        }
    }

    fn memory_size_granule() -> GranuleId {
        GranuleId::TMemorySize {
            instance: Some(1),
            memory_index: 2,
        }
    }

    fn global_granule() -> GranuleId {
        GranuleId::TGlobal {
            volatile_owner: None,
            instance: Some(1),
            global_index: 4,
        }
    }

    fn table_granule() -> GranuleId {
        GranuleId::TTable {
            instance: Some(1),
            table_index: 5,
            granule_index: 6,
        }
    }

    fn table_size_granule() -> GranuleId {
        GranuleId::TTableSize {
            instance: Some(1),
            table_index: 5,
        }
    }

    fn object_id() -> ObjectId {
        ObjectId { object_index: 7 }
    }

    fn object_payload(value: i32) -> ObjectPayload {
        ObjectPayload::Struct(vec![ObjectValue::I32(value)])
    }

    #[test]
    fn mvcc_commit_prepare_keeps_six_domains_typed_and_shares_one_record() {
        let runtime = MvccRuntime::default();
        let commit = Arc::new(CommitRecord::pending());
        let table_before =
            TableGranuleSnapshot::new(vec![TableElementSnapshot::FuncRef(10)]).unwrap();
        let table_after =
            TableGranuleSnapshot::new(vec![TableElementSnapshot::FuncRef(20)]).unwrap();
        let mut prepare = runtime.begin_prepare(commit.clone()).unwrap();

        prepare
            .prepare_memory(memory_granule(), || Ok(vec![1]), vec![2])
            .unwrap();
        prepare
            .prepare_memory_size(memory_size_granule(), || Ok(3), 4)
            .unwrap();
        prepare
            .prepare_global(
                global_granule(),
                || Ok(GlobalSnapshot::I32(5)),
                GlobalSnapshot::I64(6),
            )
            .unwrap();
        prepare
            .prepare_table(
                table_granule(),
                || Ok(table_before.clone()),
                table_after.clone(),
            )
            .unwrap();
        prepare
            .prepare_table_size(table_size_granule(), || Ok(7), 8)
            .unwrap();
        prepare
            .prepare_object(
                object_id(),
                || Ok(Some(object_payload(9))),
                object_payload(10),
            )
            .unwrap();

        let values = prepare.values();
        assert_eq!(
            values.memories.get(&memory_granule()).unwrap(),
            &PreparedValue {
                predecessor: vec![1],
                value: vec![2],
            }
        );
        assert_eq!(
            values.memory_sizes.get(&memory_size_granule()).unwrap(),
            &PreparedValue {
                predecessor: 3,
                value: 4,
            }
        );
        assert_eq!(
            values.globals.get(&global_granule()).unwrap(),
            &PreparedValue {
                predecessor: GlobalSnapshot::I32(5),
                value: GlobalSnapshot::I64(6),
            }
        );
        assert_eq!(
            values.tables.get(&table_granule()).unwrap(),
            &PreparedValue {
                predecessor: table_before,
                value: table_after,
            }
        );
        assert_eq!(
            values.table_sizes.get(&table_size_granule()).unwrap(),
            &PreparedValue {
                predecessor: 7,
                value: 8,
            }
        );
        assert_eq!(
            values.objects.get(&object_id()).unwrap(),
            &PreparedObjectValue {
                predecessor: Some(object_payload(9)),
                value: object_payload(10),
            }
        );

        assert!(Arc::ptr_eq(
            prepare
                .shard_state_for_test(memory_granule())
                .memories
                .chains
                .get(&memory_granule())
                .unwrap()
                .newest_commit_record()
                .unwrap(),
            &commit
        ));
        assert!(Arc::ptr_eq(
            prepare
                .shard_state_for_test(memory_size_granule())
                .memory_sizes
                .chains
                .get(&memory_size_granule())
                .unwrap()
                .newest_commit_record()
                .unwrap(),
            &commit
        ));
        assert!(Arc::ptr_eq(
            prepare
                .shard_state_for_test(global_granule())
                .globals
                .chains
                .get(&global_granule())
                .unwrap()
                .newest_commit_record()
                .unwrap(),
            &commit
        ));
        assert!(Arc::ptr_eq(
            prepare
                .shard_state_for_test(table_granule())
                .tables
                .chains
                .get(&table_granule())
                .unwrap()
                .newest_commit_record()
                .unwrap(),
            &commit
        ));
        assert!(Arc::ptr_eq(
            prepare
                .shard_state_for_test(table_size_granule())
                .table_sizes
                .chains
                .get(&table_size_granule())
                .unwrap()
                .newest_commit_record()
                .unwrap(),
            &commit
        ));
        assert!(Arc::ptr_eq(
            prepare
                .shard_state_for_test(GranuleId::Object { object_id: object_id() })
                .objects
                .chains
                .get(&object_id())
                .unwrap()
                .newest_commit_record()
                .unwrap(),
            &commit
        ));
    }

    #[test]
    fn mvcc_commit_prepare_late_failure_removes_earlier_appended_heads() {
        let runtime = MvccRuntime::default();
        let commit = Arc::new(CommitRecord::pending());
        let mut values = PreparedDomainValues::default();
        values.memories.insert(
            memory_granule(),
            PreparedValue {
                predecessor: vec![1],
                value: vec![2],
            },
        );
        values.memory_sizes.insert(
            global_granule(),
            PreparedValue {
                predecessor: 3,
                value: 4,
            },
        );
        let mut prepare = runtime.begin_prepare(commit.clone()).unwrap();

        let error = prepare.append_prepared_values(values).unwrap_err();

        assert!(
            error
                .to_string()
                .contains("expected a tmemory-size granule"),
            "{error:?}"
        );
        assert!(prepare.values().memories.is_empty());
        let chain = prepare
            .shard_state_for_test(memory_granule())
            .memories
            .chains
            .get(&memory_granule())
            .unwrap();
        assert_eq!(chain.version_count(), 1);
        assert!(!Arc::ptr_eq(chain.newest_commit_record().unwrap(), &commit));
    }

    #[test]
    fn baseline_fallback_and_prepare_are_one_mutex_operation() {
        let runtime = Arc::new(MvccRuntime::default());
        let entered_fallback = Arc::new(Barrier::new(2));
        let release_fallback = Arc::new(Barrier::new(2));

        let reader_runtime = runtime.clone();
        let reader_lock_probe = runtime.clone();
        let reader_entered = entered_fallback.clone();
        let reader_release = release_fallback.clone();
        let reader = std::thread::spawn(move || {
            reader_runtime.read_memory(0, memory_granule(), || {
                assert!(
                    reader_lock_probe
                        .domains
                        .try_lock_shard(shard_of_granule(&memory_granule()))
                        .unwrap()
                        .is_none()
                );
                reader_entered.wait();
                reader_release.wait();
                Ok(vec![7])
            })
        });
        entered_fallback.wait();

        let (started_tx, started_rx) = mpsc::channel();
        let (finished_tx, finished_rx) = mpsc::channel();
        let prepare_runtime = runtime.clone();
        let prepare = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let commit = Arc::new(CommitRecord::pending());
            let mut prepare = prepare_runtime.begin_prepare(commit).unwrap();
            prepare
                .prepare_memory(memory_granule(), || Ok(vec![7]), vec![8])
                .unwrap();
            finished_tx.send(()).unwrap();
        });

        started_rx.recv().unwrap();
        assert_eq!(
            finished_rx.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        release_fallback.wait();

        assert_eq!(reader.join().unwrap().unwrap(), vec![7]);
        finished_rx.recv().unwrap();
        prepare.join().unwrap();

        let state = runtime.domains.lock_granule(&memory_granule()).unwrap();
        let chain = state.memories.chains.get(&memory_granule()).unwrap();
        assert_eq!(chain.version_count(), 2);
        assert_eq!(chain.read_visible(0), Some(&vec![7]));
        assert_eq!(
            chain.newest_commit_record().unwrap().state(),
            CommitState::Pending
        );
    }

    /// Memory granules of instance 1 whose shards are pairwise distinct.
    fn granules_in_distinct_shards(count: usize) -> Vec<GranuleId> {
        let mut shards = BTreeSet::new();
        (0..)
            .map(|granule_index| GranuleId::TMemory {
                instance: Some(1),
                memory_index: 0,
                granule_index,
            })
            .filter(|granule| shards.insert(shard_of_granule(granule)))
            .take(count)
            .collect()
    }

    fn shard_set(granules: &[GranuleId]) -> DomainShardSet {
        let mut set = DomainShardSet::default();
        for granule in granules {
            set.insert_granule(granule);
        }
        set
    }

    #[test]
    fn object_and_its_granule_share_a_shard() {
        for object_index in 0..256 {
            let object = ObjectId { object_index };
            let mut by_id = DomainShardSet::default();
            by_id.insert_object(object);
            assert_eq!(
                by_id,
                shard_set(&[GranuleId::Object { object_id: object }])
            );
        }
    }

    #[test]
    fn prepare_holds_only_its_shards_and_excludes_their_readers() {
        let runtime = Arc::new(MvccRuntime::default());
        let [held, other] = granules_in_distinct_shards(2).try_into().unwrap();
        let commit = Arc::new(CommitRecord::pending());
        let mut prepare = runtime
            .begin_prepare_in(commit, shard_set(&[held]))
            .unwrap();
        prepare.prepare_memory(held, || Ok(vec![1]), vec![2]).unwrap();

        // A key in another shard is read and prepared while the guard is held.
        let free = runtime.clone();
        std::thread::spawn(move || {
            assert_eq!(free.read_memory(0, other, || Ok(vec![5])).unwrap(), vec![5]);
            let commit = Arc::new(CommitRecord::pending());
            let mut prepare = free.begin_prepare_in(commit, shard_set(&[other])).unwrap();
            prepare.prepare_memory(other, || Ok(vec![5]), vec![6]).unwrap();
        })
        .join()
        .unwrap();

        // A reader of the prepared key waits for the guard.
        let (done_tx, done_rx) = mpsc::channel();
        let blocked = runtime.clone();
        let reader = std::thread::spawn(move || {
            let value = blocked
                .read_memory(0, held, || panic!("the prepared chain exists"))
                .unwrap();
            done_tx.send(()).unwrap();
            value
        });
        assert_eq!(
            done_rx.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        drop(prepare);
        assert_eq!(reader.join().unwrap(), vec![1]);
    }

    #[test]
    fn prepare_refuses_a_key_outside_its_shards_and_keeps_nothing() {
        let runtime = MvccRuntime::default();
        let [held, outside] = granules_in_distinct_shards(2).try_into().unwrap();
        let commit = Arc::new(CommitRecord::pending());
        let mut values = PreparedDomainValues::default();
        for granule in [held, outside] {
            values.memories.insert(
                granule,
                PreparedValue {
                    predecessor: vec![1],
                    value: vec![2],
                },
            );
        }
        let mut prepare = runtime
            .begin_prepare_in(commit.clone(), shard_set(&[held]))
            .unwrap();
        let error = prepare.append_prepared_values(values).unwrap_err();
        assert!(
            error.to_string().contains("does not hold domains shard"),
            "{error:?}"
        );
        drop(prepare);
        // No version of the commit stays; the held key keeps only the
        // baseline entry its chain was created with.
        assert_eq!(runtime.granule_version_count_for_test(outside).unwrap(), 0);
        assert_eq!(runtime.granule_version_count_for_test(held).unwrap(), 1);
        assert!(!Arc::ptr_eq(
            &runtime
                .newest_commit_record_for_granule_for_test(held)
                .unwrap()
                .unwrap(),
            &commit
        ));
    }

    /// Two commits on disjoint keys that append to the same two shards in
    /// opposite orders (a memory granule first, then an object): a guard
    /// that locked each key's shard as it appended would deadlock
    /// (`mvcc_domain_shards/bad_lazy_order`); ascending acquisition cannot.
    #[test]
    fn crossing_multi_shard_prepares_do_not_deadlock() {
        let runtime = Arc::new(MvccRuntime::default());
        let [first, second] = granules_in_distinct_shards(2).try_into().unwrap();
        let object_in = |granule: GranuleId| {
            (0..)
                .map(|object_index| ObjectId { object_index })
                .find(|object| shard_of_object(*object) == shard_of_granule(&granule))
                .unwrap()
        };
        let commits = [(first, object_in(second)), (second, object_in(first))];
        let threads = commits
            .into_iter()
            .map(|(memory, object)| {
                let runtime = runtime.clone();
                std::thread::spawn(move || {
                    for _ in 0..500 {
                        let commit = Arc::new(CommitRecord::pending());
                        let mut values = PreparedDomainValues::default();
                        values.memories.insert(
                            memory,
                            PreparedValue {
                                predecessor: vec![0],
                                value: vec![1],
                            },
                        );
                        values.objects.insert(
                            object,
                            PreparedObjectValue {
                                predecessor: Some(object_payload(0)),
                                value: object_payload(1),
                            },
                        );
                        let shards = DomainShardSet::of_values(&values);
                        let mut prepare =
                            runtime.begin_prepare_in(commit.clone(), shards).unwrap();
                        prepare.append_prepared_values(values).unwrap();
                        drop(prepare);
                        commit.abort().unwrap();
                        runtime.remove_aborted_commit_versions(&commit).unwrap();
                    }
                })
            })
            .collect::<Vec<_>>();
        for thread in threads {
            thread.join().unwrap();
        }
    }

    #[test]
    fn latest_timestamp_for_unversioned_granules_is_runtime_baseline() {
        let runtime = MvccRuntime::default();
        let granules = [
            memory_granule(),
            memory_size_granule(),
            global_granule(),
            table_granule(),
            table_size_granule(),
            GranuleId::Object {
                object_id: object_id(),
            },
            GranuleId::VolatileObject {
                object_table_domain: 1,
                object_id: object_id(),
            },
            GranuleId::TData {
                instance: Some(1),
                data_index: 2,
            },
            GranuleId::TElem {
                instance: Some(1),
                elem_index: 3,
            },
        ];

        for granule in granules {
            assert_eq!(
                runtime.latest_committed_timestamp(granule).unwrap(),
                runtime.coordinator.baseline_timestamp().unwrap()
            );
        }
    }

    #[test]
    fn new_object_is_invisible_before_its_creation_timestamp() {
        let runtime = MvccRuntime::default();
        let commit = Arc::new(CommitRecord::pending());
        let mut prepare = runtime.begin_prepare(commit.clone()).unwrap();
        prepare
            .prepare_object(object_id(), || Ok(None), object_payload(11))
            .unwrap();
        drop(prepare);

        assert_eq!(
            runtime
                .read_object(0, object_id(), || panic!("chain already exists"))
                .unwrap(),
            None
        );
        commit.commit(1).unwrap();
        assert_eq!(
            runtime
                .read_object(0, object_id(), || panic!("chain already exists"))
                .unwrap(),
            None
        );
        assert_eq!(
            runtime
                .read_object(1, object_id(), || panic!("chain already exists"))
                .unwrap(),
            Some(object_payload(11))
        );
    }

    #[test]
    fn table_selection_distinguishes_no_chain_from_invisible_history() {
        let runtime = MvccRuntime::default();
        let absent = ObjectId {
            object_index: object_id().object_index + 1,
        };
        let selected = runtime
            .select_object_for_table(0, absent, || Ok(17_u32))
            .unwrap();
        assert!(matches!(selected, TableObjectSelection::Current(17)));

        let commit = Arc::new(CommitRecord::pending());
        let mut prepare = runtime.begin_prepare(commit.clone()).unwrap();
        prepare
            .prepare_object(object_id(), || Ok(None), object_payload(11))
            .unwrap();
        drop(prepare);
        let selected = runtime
            .select_object_for_table(0, object_id(), || -> Result<u32> {
                panic!("current record must not be read for an invisible chain")
            })
            .unwrap();
        assert!(matches!(selected, TableObjectSelection::Missing));
        commit.commit(1).unwrap();
        let selected = runtime
            .select_object_for_table(1, object_id(), || -> Result<u32> {
                panic!("current record must not replace selected history")
            })
            .unwrap();
        assert!(
            matches!(selected, TableObjectSelection::Version(payload) if *payload == object_payload(11))
        );
    }

    #[test]
    fn table_granule_snapshot_validates_element_limit_and_exposes_elements() {
        let valid =
            vec![TableElementSnapshot::FuncRef(0); usize::try_from(TTABLE_GRANULE_SIZE).unwrap()];
        let snapshot = TableGranuleSnapshot::new(valid.clone()).unwrap();
        assert_eq!(snapshot.elements(), valid.as_slice());

        let oversized = vec![
            TableElementSnapshot::FuncRef(0);
            usize::try_from(TTABLE_GRANULE_SIZE).unwrap() + 1
        ];
        assert_eq!(
            TableGranuleSnapshot::new(oversized)
                .unwrap_err()
                .to_string(),
            "table granule snapshot exceeds 16 elements"
        );
    }

    #[test]
    fn memory_preparation_rejects_payloads_larger_than_one_granule() {
        let runtime = MvccRuntime::default();
        let commit = Arc::new(CommitRecord::pending());
        let mut prepare = runtime.begin_prepare(commit).unwrap();
        let current_called = Arc::new(Mutex::new(false));
        let current_called_in_closure = current_called.clone();

        let error = prepare
            .prepare_memory(
                memory_granule(),
                move || {
                    *current_called_in_closure.lock().unwrap() = true;
                    Ok(vec![0])
                },
                vec![0; TMEMORY_GRANULE_SIZE + 1],
            )
            .unwrap_err();

        assert_eq!(error.to_string(), "memory granule payload exceeds 64 bytes");
        assert!(!*current_called.lock().unwrap());
        assert!(
            !prepare
                .shard_state_for_test(memory_granule())
                .memories
                .chains
                .contains_key(&memory_granule())
        );
    }

    #[test]
    fn memory_fallback_read_rejects_payloads_larger_than_one_granule() {
        let runtime = MvccRuntime::default();

        let error = runtime
            .read_memory(0, memory_granule(), || {
                Ok(vec![0; TMEMORY_GRANULE_SIZE + 1])
            })
            .unwrap_err();

        assert_eq!(error.to_string(), "memory granule payload exceeds 64 bytes");
    }

    #[test]
    fn commit_test_hook_participant_wait_is_bounded() {
        let hook = MvccCommitTestHook::new_with_timeout_for_test(1, Duration::from_millis(10));

        let error = hook.wait().unwrap_err();

        assert_eq!(
            error.to_string(),
            "timed out waiting for MVCC commit test hook release"
        );
    }

    #[test]
    fn prepare_guard_returns_typed_batch_and_releases_domain_mutex() {
        let runtime = MvccRuntime::default();
        let commit = Arc::new(CommitRecord::pending());
        let mut prepare = runtime.begin_prepare(commit).unwrap();
        prepare
            .prepare_memory(memory_granule(), || Ok(vec![1]), vec![2])
            .unwrap();

        let values = prepare.into_values();

        assert_eq!(
            values.memories.get(&memory_granule()).unwrap(),
            &PreparedValue {
                predecessor: vec![1],
                value: vec![2],
            }
        );
        assert_eq!(
            runtime
                .read_memory(0, memory_granule(), || panic!("chain already exists"))
                .unwrap(),
            vec![1]
        );
    }

    #[test]
    fn mvcc_commit_prepare_mixed_domains_stay_invisible_until_one_publication() {
        let runtime = MvccRuntime::default();
        let (commit, mut pending) = runtime.begin_pending_commit().unwrap();
        let table_before =
            TableGranuleSnapshot::new(vec![TableElementSnapshot::FuncRef(5)]).unwrap();
        let table_after =
            TableGranuleSnapshot::new(vec![TableElementSnapshot::FuncRef(6)]).unwrap();
        let mut prepare = runtime.begin_prepare(commit.clone()).unwrap();
        prepare
            .prepare_memory(memory_granule(), || Ok(vec![1]), vec![2])
            .unwrap();
        prepare
            .prepare_global(
                global_granule(),
                || Ok(GlobalSnapshot::I32(3)),
                GlobalSnapshot::I32(4),
            )
            .unwrap();
        prepare
            .prepare_table(
                table_granule(),
                || Ok(table_before.clone()),
                table_after.clone(),
            )
            .unwrap();
        prepare
            .prepare_object(
                object_id(),
                || Ok(Some(object_payload(7))),
                object_payload(8),
            )
            .unwrap();
        drop(prepare);

        let memory_record = runtime
            .newest_commit_record_for_granule_for_test(memory_granule())
            .unwrap()
            .unwrap();
        let global_record = runtime
            .newest_commit_record_for_granule_for_test(global_granule())
            .unwrap()
            .unwrap();
        let table_record = runtime
            .newest_commit_record_for_granule_for_test(table_granule())
            .unwrap()
            .unwrap();
        let object_record = runtime
            .object_newest_commit_record_for_test(object_id())
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&commit, &memory_record));
        assert!(Arc::ptr_eq(&memory_record, &global_record));
        assert!(Arc::ptr_eq(&memory_record, &table_record));
        assert!(Arc::ptr_eq(&memory_record, &object_record));

        assert_eq!(
            runtime
                .read_memory(u64::MAX - 1, memory_granule(), || {
                    panic!("prepared chain must exist")
                })
                .unwrap(),
            vec![1]
        );
        assert_eq!(
            runtime
                .read_global(u64::MAX - 1, global_granule(), || {
                    panic!("prepared chain must exist")
                })
                .unwrap(),
            GlobalSnapshot::I32(3)
        );
        assert_eq!(
            runtime
                .read_table(u64::MAX - 1, table_granule(), || {
                    panic!("prepared chain must exist")
                })
                .unwrap(),
            table_before
        );
        assert_eq!(
            runtime
                .read_object(u64::MAX - 1, object_id(), || {
                    panic!("prepared chain must exist")
                })
                .unwrap(),
            Some(object_payload(7))
        );

        let timestamp = pending.publish().unwrap();

        assert_eq!(
            runtime
                .read_memory(timestamp, memory_granule(), || {
                    panic!("prepared chain must exist")
                })
                .unwrap(),
            vec![2]
        );
        assert_eq!(
            runtime
                .read_global(timestamp, global_granule(), || {
                    panic!("prepared chain must exist")
                })
                .unwrap(),
            GlobalSnapshot::I32(4)
        );
        assert_eq!(
            runtime
                .read_table(timestamp, table_granule(), || {
                    panic!("prepared chain must exist")
                })
                .unwrap(),
            table_after
        );
        assert_eq!(
            runtime
                .read_object(timestamp, object_id(), || {
                    panic!("prepared chain must exist")
                })
                .unwrap(),
            Some(object_payload(8))
        );
    }

    #[test]
    fn mvcc_snapshot_aliases_keep_identity_across_object_point_updates() -> Result<()> {
        let runtime = MvccRuntime::default();
        let object = object_id();
        let global = GlobalSnapshot::PersistentObjectRef(object);
        let table =
            TableGranuleSnapshot::new(vec![TableElementSnapshot::PersistentObjectRef(object)])?;
        let (first, mut pending) = runtime.begin_pending_commit()?;
        let mut prepare = runtime.begin_prepare(first)?;
        prepare.prepare_global(global_granule(), || Ok(global), global)?;
        prepare.prepare_table(table_granule(), || Ok(table.clone()), table.clone())?;
        prepare.prepare_object(object, || Ok(Some(object_payload(17))), object_payload(17))?;
        let retained = prepare.into_values();
        let before = pending.publish()?;

        let (second, mut pending) = runtime.begin_pending_commit()?;
        let mut prepare = runtime.begin_prepare(second)?;
        prepare.prepare_object(
            object,
            || panic!("object history already exists"),
            object_payload(29),
        )?;
        drop(prepare);
        let after = pending.publish()?;
        for snapshot in [before, after] {
            assert_eq!(
                runtime.read_global(snapshot, global_granule(), || panic!(
                    "global history already exists"
                ))?,
                global
            );
            assert_eq!(
                runtime.read_table(snapshot, table_granule(), || panic!(
                    "table history already exists"
                ))?,
                table
            );
        }
        assert_eq!(
            runtime.read_object(before, object, || panic!("object history already exists"))?,
            Some(object_payload(17))
        );
        assert_eq!(
            runtime.read_object(after, object, || panic!("object history already exists"))?,
            Some(object_payload(29))
        );
        // A forced terminal retry retains identities, so it cannot reinstall
        // the physical reference that existed before the point update.
        assert_eq!(retained.globals[&global_granule()].value, global);
        assert_eq!(retained.tables[&table_granule()].value, table);
        Ok(())
    }

    #[cfg(feature = "transaction-address-offset")]
    #[test]
    fn mvcc_snapshot_prepare_rejects_physical_object_words_before_history_install() -> Result<()> {
        use crate::runtime::transaction::direct_address::{DirectRef, PersistentDirectRef};
        for raw in [
            DirectRef::Volatile(7).as_raw()?,
            PersistentDirectRef::new(0x1_0000_0040, 4096)?.as_raw(),
        ] {
            let runtime = MvccRuntime::default();
            let (commit, _pending) = runtime.begin_pending_commit()?;
            let mut prepare = runtime.begin_prepare(commit)?;
            let physical = GlobalSnapshot::TxnRef(raw);
            assert!(
                prepare
                    .prepare_global(global_granule(), || Ok(physical), GlobalSnapshot::I32(0))
                    .is_err()
            );
            assert!(
                prepare
                    .prepare_global(global_granule(), || Ok(GlobalSnapshot::I32(0)), physical)
                    .is_err()
            );
            let physical = TableGranuleSnapshot::new(vec![TableElementSnapshot::TxnRef(raw)])?;
            let empty = TableGranuleSnapshot::new(vec![])?;
            assert!(
                prepare
                    .prepare_table(table_granule(), || Ok(physical.clone()), empty.clone())
                    .is_err()
            );
            assert!(
                prepare
                    .prepare_table(table_granule(), || Ok(empty), physical)
                    .is_err()
            );
            assert!(prepare.values().globals.is_empty());
            assert!(prepare.values().tables.is_empty());
            drop(prepare);
            assert_eq!(runtime.granule_version_count_for_test(global_granule())?, 0);
            assert_eq!(runtime.granule_version_count_for_test(table_granule())?, 0);
        }
        Ok(())
    }
}
