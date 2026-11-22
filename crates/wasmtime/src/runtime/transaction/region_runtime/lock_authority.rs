//! Concurrency-control authority, sharded by granule.
//!
//! Policy state (owners, read versions, timestamps) and semantic granule
//! versions live in one of [`SHARDS`] granule shards, chosen by hashing the
//! granule. Per-transaction status (terminal commit, conflict-aborted, and the
//! set of granule shards the transaction touched) lives in a status shard
//! chosen by transaction id.
//!
//! Lock order: granule shards in ascending index, then status shards in
//! ascending index. An operation locks every shard whose state it reads or
//! writes, so it is atomic with respect to every other operation that shares
//! a shard, exactly as under the former single mutex. Operations that may act
//! on another transaction (a conflict with a foreign owner, which can abort
//! it everywhere) take every shard.
//!
//! Read witnesses (non-MVCC): each granule shard has an epoch that is odd
//! while a guard holds the shard and advances when it is released; a terminal
//! clock advances on every terminal-commit begin and end. A witness packs the
//! terminal generation (high 32 bits) with the granule shard's next even
//! epoch (low 32 bits, shard index in bits 1..7). It stays valid only while
//! neither moves, which covers every authority access that the former global
//! epoch covered for that granule.
use super::*;
use crate::runtime::transaction::concurrency::SELECTED_POLICY_WAITS;
use crate::runtime::transaction::visibility::Visibility;
use core::ops::{Deref, DerefMut};
use std::sync::atomic::AtomicBool;

pub(super) const SHARDS: usize = 64;
const SHARD_MASK: u64 = SHARDS as u64 - 1;
const EPOCH_STEP: u64 = 2 * SHARDS as u64;
const EPOCH_LIMIT: u64 = 1 << 32;
/// Whether held shards advance their witness epochs and terminal commits
/// their generation (`Visibility::READ_WITNESSES`). MVCC builds keep the
/// epochs at their initial values.
pub(super) const READ_WITNESSES: bool = <SelectedVisibility as Visibility>::READ_WITNESSES;

const POISONED: &str = "transaction lock authority lock poisoned";

#[derive(Debug, Default)]
#[repr(align(128))]
struct Padded<T>(T);

#[derive(Debug, Default)]
pub(super) struct GranuleShard {
    pub(super) concurrency: ConcurrencyControlState,
    pub(super) granule_versions: BTreeMap<GranuleId, u64>,
}

#[derive(Debug, Default)]
pub(super) struct StatusShard {
    pub(super) conflict_aborted_transactions: BTreeSet<TransactionId>,
    pub(super) terminal_commits: BTreeSet<TransactionId>,
    /// Granule shards each live transaction has touched, one bit per shard.
    touched: BTreeMap<TransactionId, u64>,
}

impl StatusShard {
    pub(super) fn touched_by(&self, transaction: TransactionId) -> u64 {
        self.touched.get(&transaction).copied().unwrap_or(0)
    }

    pub(super) fn forget_touched(&mut self, transaction: TransactionId) {
        self.touched.remove(&transaction);
    }
}

#[derive(Debug)]
struct TerminalClock {
    pending: AtomicU64,
    generation: AtomicU64,
}

#[derive(Debug)]
pub(super) struct LockAuthority {
    granules: [Padded<Mutex<GranuleShard>>; SHARDS],
    statuses: [Padded<Mutex<StatusShard>>; SHARDS],
    epochs: [Padded<AtomicU64>; SHARDS],
    terminal: Padded<TerminalClock>,
    poisoned: AtomicBool,
    /// Priority timestamps shared by every shard's policy.
    pub(super) timestamps: Arc<crate::runtime::transaction::concurrency::TransactionTimestamps>,
    /// Bumped (and broadcast) whenever a transaction releases its locks, is
    /// wounded, or ends its terminal commit; conflict waiters sleep on it.
    /// Only a waiting policy (`ConcurrencyControl::WAITS`) has waiters, so
    /// in every other build it is never touched.
    pub(super) release_signal: ReleaseSignal,
    /// The domain's one certification authority: MVCC commits and the
    /// single-version commits of a certifying policy take permits from it
    /// (`concurrency::CERTIFICATION_AUTHORITY`).
    certification: Arc<OptimisticCertificationAuthority>,
    #[cfg(test)]
    pub(super) fail_release_transaction_once_for_test: AtomicBool,
    #[cfg(test)]
    pub(super) fail_commit_transaction_once_for_test: AtomicBool,
}

/// A release epoch with a condition variable. Notifiers bump it after they
/// have dropped every authority lock; waiters read it before acquiring and
/// sleep only while it is unchanged, so no release is missed.
///
/// The only waiter is `wait_for_conflict_holder`, which only a waiting
/// policy reaches (`SELECTED_POLICY_WAITS`). Under any other policy nothing
/// reads the epoch or sleeps on the condition variable, so `notify` folds to
/// nothing at compile time: it would otherwise lock the epoch and make a
/// `FUTEX_WAKE` system call (`Condvar::notify_all` always does) on every
/// release and terminal commit.
#[derive(Debug, Default)]
pub(super) struct ReleaseSignal {
    epoch: Mutex<u64>,
    changed: std::sync::Condvar,
}

impl ReleaseSignal {
    pub(super) fn epoch(&self) -> u64 {
        debug_assert!(SELECTED_POLICY_WAITS, "only a waiting policy reads the release epoch");
        *self.epoch.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn notify(&self) {
        if !SELECTED_POLICY_WAITS {
            return;
        }
        let mut epoch = self.epoch.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *epoch = epoch.wrapping_add(1);
        drop(epoch);
        self.changed.notify_all();
    }

    /// Sleeps until the epoch differs from `seen` or `timeout` passes.
    /// Returns whether the epoch changed.
    pub(super) fn wait_while(&self, seen: u64, timeout: std::time::Duration) -> bool {
        debug_assert!(SELECTED_POLICY_WAITS, "only a waiting policy waits for a release");
        let epoch = self.epoch.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let (epoch, _) = self
            .changed
            .wait_timeout_while(epoch, timeout, |epoch| *epoch == seen)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *epoch != seen
    }
}

impl Default for LockAuthority {
    fn default() -> Self {
        let template = ConcurrencyControlState::default();
        let certification = template.optimistic_certification_authority();
        let granules = core::array::from_fn(|_| {
            Padded(Mutex::new(GranuleShard {
                concurrency: template.sharing_certification(),
                granule_versions: BTreeMap::new(),
            }))
        });
        Self {
            granules,
            statuses: core::array::from_fn(|_| Padded(Mutex::new(StatusShard::default()))),
            epochs: core::array::from_fn(|shard| {
                Padded(AtomicU64::new(EPOCH_STEP + 2 * shard as u64))
            }),
            terminal: Padded(TerminalClock {
                pending: AtomicU64::new(0),
                generation: AtomicU64::new(1),
            }),
            poisoned: AtomicBool::new(false),
            timestamps: template.timestamps().clone(),
            release_signal: ReleaseSignal::default(),
            certification,
            #[cfg(test)]
            fail_release_transaction_once_for_test: AtomicBool::new(false),
            #[cfg(test)]
            fail_commit_transaction_once_for_test: AtomicBool::new(false),
        }
    }
}

pub(super) fn granule_shard(granule: &GranuleId) -> usize {
    // The top bits carry the most mixing.
    (super::super::concurrency::granule_hash(granule) >> (64 - SHARDS.trailing_zeros())) as usize
}

/// Granule versions already split by shard, so installing them moves maps.
pub(super) type ShardedGranuleVersions = Vec<BTreeMap<GranuleId, u64>>;

pub(super) fn split_granule_versions(versions: BTreeMap<GranuleId, u64>) -> ShardedGranuleVersions {
    let mut shards: ShardedGranuleVersions = (0..SHARDS).map(|_| BTreeMap::new()).collect();
    for (granule, version) in versions {
        shards[granule_shard(&granule)].insert(granule, version);
    }
    shards
}

pub(super) fn status_shard(transaction: TransactionId) -> usize {
    (transaction.0 & SHARD_MASK) as usize
}

fn bit(shard: usize) -> u64 {
    1 << shard
}

/// One held granule shard. Non-MVCC builds keep its witness epoch odd while
/// held and publish the next even epoch on release.
pub(super) struct GranuleGuard<'a> {
    guard: MutexGuard<'a, GranuleShard>,
    poisoned: &'a AtomicBool,
    /// Like `Mutex`, only a panic that starts while the guard is held
    /// poisons: cleanup during an unwind may still use the authority.
    panicking_at_lock: bool,
    epoch: &'a AtomicU64,
    pub(super) future_even: u64,
}

impl Deref for GranuleGuard<'_> {
    type Target = GranuleShard;
    fn deref(&self) -> &GranuleShard {
        &self.guard
    }
}

impl DerefMut for GranuleGuard<'_> {
    fn deref_mut(&mut self) -> &mut GranuleShard {
        &mut self.guard
    }
}

impl Drop for GranuleGuard<'_> {
    fn drop(&mut self) {
        let panicking = std::thread::panicking();
        if panicking && !self.panicking_at_lock {
            self.poisoned.store(true, Ordering::Release);
        }
        if READ_WITNESSES {
            self.epoch.store(
                if panicking { 0 } else { self.future_even },
                Ordering::Release,
            );
        }
    }
}

pub(super) struct StatusGuard<'a> {
    guard: MutexGuard<'a, StatusShard>,
    poisoned: &'a AtomicBool,
    panicking_at_lock: bool,
}

impl Deref for StatusGuard<'_> {
    type Target = StatusShard;
    fn deref(&self) -> &StatusShard {
        &self.guard
    }
}

impl DerefMut for StatusGuard<'_> {
    fn deref_mut(&mut self) -> &mut StatusShard {
        &mut self.guard
    }
}

impl Drop for StatusGuard<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() && !self.panicking_at_lock {
            self.poisoned.store(true, Ordering::Release);
        }
    }
}

impl LockAuthority {
    fn poison(&self) {
        self.poisoned.store(true, Ordering::Release);
        if READ_WITNESSES {
            for epoch in &self.epochs {
                epoch.0.store(0, Ordering::Release);
            }
        }
    }

    pub(super) fn is_poisoned(&self) -> bool {
        self.poisoned.load(Ordering::Acquire)
    }

    fn lock<'a, T>(&'a self, mutex: &'a Mutex<T>) -> Result<MutexGuard<'a, T>> {
        let guard = mutex.lock().map_err(|_| {
            self.poison();
            crate::format_err!("{POISONED}")
        })?;
        ensure!(!self.is_poisoned(), "{POISONED}");
        Ok(guard)
    }

    #[cfg(test)]
    fn try_lock<'a, T>(&'a self, mutex: &'a Mutex<T>) -> Result<MutexGuard<'a, T>> {
        let guard = match mutex.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => {
                bail!("transaction lock authority lock was unexpectedly held")
            }
            Err(TryLockError::Poisoned(_)) => {
                self.poison();
                bail!("{POISONED}")
            }
        };
        ensure!(!self.is_poisoned(), "{POISONED}");
        Ok(guard)
    }

    fn wrap_granule<'a>(
        &'a self,
        shard: usize,
        guard: MutexGuard<'a, GranuleShard>,
    ) -> GranuleGuard<'a> {
        let epoch = &self.epochs[shard].0;
        let mut future_even = 0;
        if READ_WITNESSES {
            let current = epoch.load(Ordering::Relaxed);
            future_even = if current != 0
                && current % 2 == 0
                && current + EPOCH_STEP < EPOCH_LIMIT
            {
                current + EPOCH_STEP
            } else {
                0
            };
            // AcqRel keeps protected accesses after the invalidation. Zero is
            // sticky: exhaustion never wraps into an issued witness.
            epoch.swap(
                if future_even == 0 { 0 } else { current + 1 },
                Ordering::AcqRel,
            );
        }
        GranuleGuard {
            guard,
            poisoned: &self.poisoned,
            panicking_at_lock: std::thread::panicking(),
            epoch,
            future_even,
        }
    }

    pub(super) fn granule(&self, shard: usize) -> Result<GranuleGuard<'_>> {
        let guard = self.lock(&self.granules[shard].0)?;
        Ok(self.wrap_granule(shard, guard))
    }

    #[cfg(test)]
    pub(super) fn try_granule(&self, shard: usize) -> Result<GranuleGuard<'_>> {
        let guard = self.try_lock(&self.granules[shard].0)?;
        Ok(self.wrap_granule(shard, guard))
    }

    pub(super) fn status(&self, shard: usize) -> Result<StatusGuard<'_>> {
        Ok(StatusGuard {
            guard: self.lock(&self.statuses[shard].0)?,
            poisoned: &self.poisoned,
            panicking_at_lock: std::thread::panicking(),
        })
    }

    /// Takes the shards in `mask`, ascending, into `guards` (empty on
    /// entry). Filled in place: the guards are not moved afterwards.
    pub(super) fn granules<'a>(&'a self, guards: &mut ShardGuards<'a>, mask: u64) -> Result<()> {
        debug_assert!(guards.is_empty());
        let mut rest = mask;
        while rest != 0 {
            let shard = rest.trailing_zeros() as usize;
            rest &= rest - 1;
            guards.push(shard, self.granule(shard)?);
        }
        Ok(())
    }

    pub(super) fn all(&self) -> Result<AllGuard<'_>> {
        let granules = (0..SHARDS)
            .map(|shard| self.granule(shard))
            .collect::<Result<Vec<_>>>()?;
        let statuses = (0..SHARDS)
            .map(|shard| self.status(shard))
            .collect::<Result<Vec<_>>>()?;
        Ok(AllGuard {
            granules,
            statuses,
            #[cfg(all(test, not(feature = "transaction-mvcc")))]
            authority: self,
        })
    }

    /// Records that `transaction` has state in granule shard `shard`. Called
    /// with that shard held; the status shard comes after it in lock order.
    pub(super) fn note_touched(&self, transaction: TransactionId, shard: usize) -> Result<()> {
        let mut status = self.status(status_shard(transaction))?;
        *status.touched.entry(transaction).or_insert(0) |= bit(shard);
        Ok(())
    }

    pub(super) fn touched(&self, transaction: TransactionId) -> Result<u64> {
        Ok(self
            .status(status_shard(transaction))?
            .touched
            .get(&transaction)
            .copied()
            .unwrap_or(0))
    }

    pub(super) fn certification(&self) -> Result<Arc<OptimisticCertificationAuthority>> {
        ensure!(!self.is_poisoned(), "{POISONED}");
        Ok(self.certification.clone())
    }

    /// `certification` without touching the shared count.
    pub(super) fn certification_ref(&self) -> Result<&Arc<OptimisticCertificationAuthority>> {
        ensure!(!self.is_poisoned(), "{POISONED}");
        Ok(&self.certification)
    }

    pub(super) fn terminal_began(&self) {
        if !READ_WITNESSES {
            return;
        }
        // Pending before generation: a capture reads the generation first, so
        // it either sees this begin pending or sees its generation move.
        self.terminal.0.pending.fetch_add(1, Ordering::SeqCst);
        self.terminal.0.generation.fetch_add(1, Ordering::SeqCst);
    }

    pub(super) fn terminal_ended(&self) {
        if !READ_WITNESSES {
            return;
        }
        self.terminal.0.pending.fetch_sub(1, Ordering::SeqCst);
        self.terminal.0.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// The terminal generation a new witness may carry, or `None` while any
    /// terminal commit is pending (or the generation is exhausted).
    pub(super) fn witness_terminal_generation(&self) -> Option<u64> {
        let generation = self.terminal.0.generation.load(Ordering::SeqCst);
        let pending = self.terminal.0.pending.load(Ordering::SeqCst);
        (pending == 0 && generation < EPOCH_LIMIT).then_some(generation)
    }

    pub(super) fn witness(generation: u64, future_even: u64) -> Option<u64> {
        (future_even != 0).then(|| (generation << 32) | future_even)
    }

    pub(super) fn validate_witness(&self, witness: u64) -> bool {
        let epoch = witness & (EPOCH_LIMIT - 1);
        if epoch == 0 || epoch % 2 != 0 {
            return false;
        }
        let shard = ((epoch >> 1) & SHARD_MASK) as usize;
        self.epochs[shard].0.load(Ordering::Acquire) == epoch
            && self.terminal.0.generation.load(Ordering::Acquire) == witness >> 32
            && !self.is_poisoned()
    }

    #[cfg(all(test, not(feature = "transaction-mvcc")))]
    pub(super) fn set_epoch_for_test(&self, shard: usize, value: u64) {
        self.epochs[shard].0.store(value, Ordering::Release);
    }

    #[cfg(all(test, not(feature = "transaction-mvcc")))]
    pub(super) fn epoch_for_test(&self, shard: usize) -> u64 {
        self.epochs[shard].0.load(Ordering::Acquire)
    }
}

/// Held granule shards in ascending order (`LockAuthority::granules`). A
/// transaction touches few shards (a Zero cold transaction two), so the
/// first `INLINE_GUARDS` are kept inline and only more than that allocate.
/// It is filled in place and never moved, which would copy the inline slots.
pub(super) struct ShardGuards<'a> {
    inline: [Option<(usize, GranuleGuard<'a>)>; INLINE_GUARDS],
    spill: Vec<(usize, GranuleGuard<'a>)>,
    len: usize,
}

const INLINE_GUARDS: usize = 4;

impl<'a> ShardGuards<'a> {
    pub(super) const fn new() -> Self {
        Self {
            inline: [const { None }; INLINE_GUARDS],
            spill: Vec::new(),
            len: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn push(&mut self, shard: usize, guard: GranuleGuard<'a>) {
        match self.inline.get_mut(self.len) {
            Some(slot) => *slot = Some((shard, guard)),
            None => self.spill.push((shard, guard)),
        }
        self.len += 1;
    }

    /// Releases every held shard, in ascending order.
    pub(super) fn clear(&mut self) {
        for slot in &mut self.inline {
            *slot = None;
        }
        self.spill.clear();
        self.len = 0;
    }

    fn entries_mut(&mut self) -> impl Iterator<Item = &mut (usize, GranuleGuard<'a>)> {
        self.inline
            .iter_mut()
            .take(self.len)
            .flatten()
            .chain(self.spill.iter_mut())
    }

    /// Every held shard, ascending.
    pub(super) fn iter_mut(&mut self) -> impl Iterator<Item = &mut GranuleShard> {
        self.entries_mut().map(|(_, guard)| &mut **guard)
    }

    /// The held shard `shard`, if it is one of them.
    pub(super) fn shard_mut(&mut self, shard: usize) -> Option<&mut GranuleShard> {
        self.entries_mut()
            .find(|(held, _)| *held == shard)
            .map(|(_, guard)| &mut **guard)
    }
}

/// Every shard, for maintenance and for operations that may act on another
/// transaction.
pub(super) struct AllGuard<'a> {
    granules: Vec<GranuleGuard<'a>>,
    statuses: Vec<StatusGuard<'a>>,
    #[cfg(all(test, not(feature = "transaction-mvcc")))]
    authority: &'a LockAuthority,
}

impl AllGuard<'_> {
    pub(super) fn shard(&self, granule: GranuleId) -> &GranuleShard {
        &self.granules[granule_shard(&granule)]
    }

    pub(super) fn shard_mut(&mut self, granule: GranuleId) -> &mut GranuleShard {
        &mut self.granules[granule_shard(&granule)]
    }

    pub(super) fn status(&self, transaction: TransactionId) -> &StatusShard {
        &self.statuses[status_shard(transaction)]
    }

    pub(super) fn status_mut(&mut self, transaction: TransactionId) -> &mut StatusShard {
        &mut self.statuses[status_shard(transaction)]
    }

    pub(super) fn note_touched(&mut self, transaction: TransactionId, granule: GranuleId) {
        let shard = granule_shard(&granule);
        *self
            .status_mut(transaction)
            .touched
            .entry(transaction)
            .or_insert(0) |= bit(shard);
    }

    pub(super) fn owner_for_granule(&self, granule: GranuleId) -> Option<TransactionId> {
        self.shard(granule).concurrency.owner_for_granule(granule)
    }

    pub(super) fn is_terminal(&self, transaction: TransactionId) -> bool {
        self.status(transaction)
            .terminal_commits
            .contains(&transaction)
    }

    /// Releases `transaction`'s policy state in every shard (a wounded owner).
    pub(super) fn release_policy_everywhere(&mut self, transaction: TransactionId) {
        for shard in &mut self.granules {
            shard.concurrency.release_transaction(transaction);
        }
    }

    pub(super) fn granule_version(&self, granule: GranuleId) -> u64 {
        self.shard(granule)
            .granule_versions
            .get(&granule)
            .copied()
            .unwrap_or(0)
    }

    pub(super) fn set_granule_version(&mut self, granule: GranuleId, version: u64) {
        self.shard_mut(granule)
            .granule_versions
            .insert(granule, version);
    }

    pub(super) fn remove_granule_version(&mut self, granule: GranuleId) {
        self.shard_mut(granule).granule_versions.remove(&granule);
    }

    pub(super) fn granule_versions(&self) -> BTreeMap<GranuleId, u64> {
        self.granules
            .iter()
            .flat_map(|shard| shard.granule_versions.iter().map(|(g, v)| (*g, *v)))
            .collect()
    }

    pub(super) fn take_granule_versions(&mut self) -> BTreeMap<GranuleId, u64> {
        let mut all = BTreeMap::new();
        for shard in &mut self.granules {
            all.append(&mut shard.granule_versions);
        }
        all
    }

    /// Swaps in pre-split versions without allocating.
    pub(super) fn swap_granule_versions(
        &mut self,
        mut versions: ShardedGranuleVersions,
    ) -> ShardedGranuleVersions {
        for (shard, versions) in self.granules.iter_mut().zip(versions.iter_mut()) {
            core::mem::swap(&mut shard.granule_versions, versions);
        }
        versions
    }

    #[cfg(test)]
    pub(super) fn granule_version_keys(&self) -> impl Iterator<Item = &GranuleId> {
        self.granules
            .iter()
            .flat_map(|shard| shard.granule_versions.keys())
    }

    #[cfg(test)]
    pub(super) fn terminal_commit_count(&self) -> usize {
        self.statuses
            .iter()
            .map(|status| status.terminal_commits.len())
            .sum()
    }

    #[cfg(test)]
    pub(super) fn read_granules_for_transaction(&self, transaction: TransactionId) -> Vec<GranuleId> {
        let mut granules: Vec<_> = self
            .granules
            .iter()
            .flat_map(|shard| shard.concurrency.read_granules_for_transaction(transaction))
            .collect();
        granules.sort();
        granules
    }

    #[cfg(test)]
    pub(super) fn write_granules_for_transaction(
        &self,
        transaction: TransactionId,
    ) -> Vec<GranuleId> {
        let mut granules: Vec<_> = self
            .granules
            .iter()
            .flat_map(|shard| shard.concurrency.write_granules_for_transaction(transaction))
            .collect();
        granules.sort();
        granules
    }

    /// The witness this guard will publish for shard 0.
    #[cfg(all(test, not(feature = "transaction-mvcc")))]
    pub(super) fn future_even(&self) -> u64 {
        let generation = self.authority.terminal.0.generation.load(Ordering::SeqCst);
        LockAuthority::witness(generation, self.granules[0].future_even).unwrap_or(0)
    }
}
