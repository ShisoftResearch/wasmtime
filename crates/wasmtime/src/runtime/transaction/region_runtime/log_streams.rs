//! Durable log segment assignment, sharded by stream.
//!
//! A Store leases a fresh stream, binds it to a scope, and keeps it across
//! transactions while their outcomes are clean (`TransactionState::
//! held_log_segment`); it releases or retires the stream otherwise. Names are
//! never reissued. Each operation names one stream, and consecutive names land
//! in different shards. Names come from an atomic high-water (the cohort's
//! shared issuer once attached, a local one before), so issuing takes no lock
//! beyond the new name's shard.
//!
//! The cohort authority (issuer, selected birth floor, revisions, slots)
//! changes only under `gc_state` with no user permit, and is read per commit.
//! The registry mutex holds it; each change publishes a copy under a fresh
//! process-unique version, which threads cache, so a reader with a current
//! cache takes no lock.
//!
//! Lock order: `gc_state`, then the registry, then shards in ascending order.
//! Whole-registry operations take every shard ([`LogSegmentsGuard`]); a
//! per-stream operation takes the authority (if needed) before its shards.
use super::*;
use core::ops::{Deref, DerefMut};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU32;

const SHARDS: usize = 64;

#[derive(Debug, Default)]
#[repr(align(128))]
struct Padded<T>(T);

fn shard_of(stream_id: u32) -> usize {
    stream_id as usize % SHARDS
}

fn poisoned() -> crate::Error {
    crate::format_err!("transaction log segment registry lock poisoned")
}

/// Process-unique, so a thread's cache can never match another runtime's.
fn next_authority_version() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The authority fields per-stream operations read, as last published.
/// Slots are compared by address: the registry keeps them alive while this
/// copy is current, so an address names one slot.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct StreamAuthority {
    pub(super) has_issuer: bool,
    pub(super) selected_birth_floor: Option<u32>,
    pub(super) publication_authority: Option<Vec<(ControlScope, AppendPolicyRevision)>>,
    pub(super) slots: Vec<usize>,
}

/// One shard's streams. Few are live at once, so vectors keep their capacity
/// and the hot path allocates nothing.
#[derive(Debug, Default)]
pub(super) struct StreamShard {
    assigned: Vec<(u32, AssignedDurableSegment)>,
    retired: Vec<u32>,
    reclaim_on_release: Vec<u32>,
    /// Bumped by every assignment change; capture headers sum these.
    epoch: u64,
}

impl StreamShard {
    pub(super) fn assigned(&self, stream_id: u32) -> Option<&AssignedDurableSegment> {
        self.assigned
            .iter()
            .find(|(id, _)| *id == stream_id)
            .map(|(_, assigned)| assigned)
    }

    fn assigned_index(&self, stream_id: u32) -> Option<usize> {
        self.assigned.iter().position(|(id, _)| *id == stream_id)
    }

    pub(super) fn owns(&self, segment: DurableLogSegment) -> bool {
        self.assigned(segment.stream_id)
            .is_some_and(|assigned| assigned.lease_id == segment.lease_id)
    }

    /// `false`, changing nothing, if the name is already assigned.
    pub(super) fn insert_assigned(
        &mut self,
        stream_id: u32,
        assigned: AssignedDurableSegment,
    ) -> bool {
        if self.assigned_index(stream_id).is_some() {
            return false;
        }
        self.epoch += 1;
        self.assigned.push((stream_id, assigned));
        true
    }

    pub(super) fn remove_assigned(&mut self, stream_id: u32) -> Option<AssignedDurableSegment> {
        let index = self.assigned_index(stream_id)?;
        self.epoch += 1;
        Some(self.assigned.swap_remove(index).1)
    }

    pub(super) fn set_assigned_scope(&mut self, stream_id: u32, scope: ControlScope) {
        let index = self
            .assigned_index(stream_id)
            .expect("scoped stream is assigned");
        if self.assigned[index].1.scope != Some(scope) {
            self.epoch += 1;
            self.assigned[index].1.scope = Some(scope);
        }
    }

    pub(super) fn retire(&mut self, stream_id: u32) {
        if !self.retired.contains(&stream_id) {
            self.retired.push(stream_id);
        }
    }

    /// Remove a retired name; `true` if it was retired.
    pub(super) fn unretire(&mut self, stream_id: u32) -> bool {
        take(&mut self.retired, stream_id)
    }

    pub(super) fn mark_reclaim_on_release(&mut self, stream_id: u32) {
        if !self.reclaim_on_release.contains(&stream_id) {
            self.reclaim_on_release.push(stream_id);
        }
    }

    pub(super) fn take_reclaim_on_release(&mut self, stream_id: u32) -> bool {
        take(&mut self.reclaim_on_release, stream_id)
    }

    /// Cleanup of `stream_id` finished: settle its retirement accounting.
    /// Completing cleanup never recycles the numeric name as a birth.
    pub(super) fn complete_cleanup(&mut self, stream_id: u32) {
        if self.unretire(stream_id) {
            // The next fresh issuance must remain above this retired name.
        } else if self.assigned(stream_id).is_some() {
            // Cleanup can finish after clear_active decides to retire this
            // still-assigned stream but before the release itself. Preserve
            // the reclamation across that race so release cannot strand it.
            self.mark_reclaim_on_release(stream_id);
        }
    }

    /// Release an owned lease; a stale or foreign one changes nothing.
    pub(super) fn release(&mut self, segment: DurableLogSegment, release: LogSegmentRelease) {
        if !self.owns(segment) {
            return;
        }
        self.remove_assigned(segment.stream_id);
        let reclaim_on_release = self.take_reclaim_on_release(segment.stream_id);
        if matches!(release, LogSegmentRelease::Reusable)
            || (matches!(release, LogSegmentRelease::PendingCleanup) && reclaim_on_release)
        {
            // Cleanup is complete; the numeric name stays burned for births.
        } else {
            self.retire(segment.stream_id);
        }
    }

    /// The old name of a rebind leaves the assignment; a scoped rebind can
    /// leave old physical object/undo history, so it stays a cleanup
    /// candidate unless cleanup already completed.
    fn retire_rebound(&mut self, stream_id: u32) {
        self.remove_assigned(stream_id);
        if !self.take_reclaim_on_release(stream_id) {
            self.retire(stream_id);
        }
    }
}

fn take(set: &mut Vec<u32>, stream_id: u32) -> bool {
    match set.iter().position(|id| *id == stream_id) {
        Some(index) => {
            set.swap_remove(index);
            true
        }
        None => false,
    }
}

#[derive(Debug)]
pub(super) struct LogStreams {
    shards: [Padded<Mutex<StreamShard>>; SHARDS],
    /// Set once, under the registry lock: a runtime never changes cohort.
    issuer: OnceLock<Arc<DurableStreamIssuer>>,
    /// High-water of names issued here. Once an issuer is attached it holds
    /// every later name, so this only rises by restoration and installation.
    local_next: Padded<AtomicU32>,
    /// Version of the registry's published authority.
    version: Padded<AtomicU64>,
}

impl Default for LogStreams {
    fn default() -> Self {
        Self {
            shards: core::array::from_fn(|_| Padded::default()),
            issuer: OnceLock::new(),
            local_next: Padded(AtomicU32::new(FIRST_DURABLE_LOG_SEGMENT_STREAM_ID)),
            version: Padded(AtomicU64::new(next_authority_version())),
        }
    }
}

impl LogStreams {
    pub(super) fn shard(&self, stream_id: u32) -> Result<MutexGuard<'_, StreamShard>> {
        self.shards[shard_of(stream_id)]
            .0
            .lock()
            .map_err(|_| poisoned())
    }

    /// The shards of `a` and `b`, in that order, locked in ascending shard
    /// order; `None` for `b` if they share a shard.
    pub(super) fn shard_pair(
        &self,
        a: u32,
        b: u32,
    ) -> Result<(MutexGuard<'_, StreamShard>, Option<MutexGuard<'_, StreamShard>>)> {
        let (sa, sb) = (shard_of(a), shard_of(b));
        if sa == sb {
            return Ok((self.shard(a)?, None));
        }
        let lock = |index: usize| self.shards[index].0.lock().map_err(|_| poisoned());
        if sa < sb {
            let first = lock(sa)?;
            Ok((first, Some(lock(sb)?)))
        } else {
            let second = lock(sb)?;
            Ok((lock(sa)?, Some(second)))
        }
    }

    pub(super) fn issuer(&self) -> Option<&Arc<DurableStreamIssuer>> {
        self.issuer.get()
    }

    pub(super) fn current_next(&self) -> Result<u32> {
        let local = self.local_next.0.load(Ordering::Acquire);
        Ok(match self.issuer() {
            Some(issuer) => local.max(issuer.next_stream_id()?),
            None => local,
        })
    }

    pub(super) fn raise_local_next(&self, next: u32) {
        self.local_next.0.fetch_max(next, Ordering::AcqRel);
    }

    /// Consume a lease identity, then a fresh name. Handle identity
    /// exhaustion is checked before consuming a shared name.
    fn reserve(&self) -> Result<(u32, AssignedDurableSegment)> {
        let lease_id = NEXT_DURABLE_SEGMENT_LEASE_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| crate::format_err!("durable segment lease identity exhausted"))?;
        let (stream_id, shared_issuance) = match self.issuer() {
            // Every pre-attachment local name is below the issuer's floor.
            Some(issuer) => (
                issuer.issue_at_least(self.local_next.0.load(Ordering::Acquire))?,
                true,
            ),
            None => {
                let mut current = self.local_next.0.load(Ordering::Acquire);
                loop {
                    let stream = current.max(FIRST_DURABLE_LOG_SEGMENT_STREAM_ID);
                    ensure!(
                        stream <= MAX_DURABLE_LOG_SEGMENT_STREAM_ID,
                        "durable log segment stream id exhausted"
                    );
                    match self.local_next.0.compare_exchange_weak(
                        current,
                        stream + 1,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => break (stream, false),
                        Err(observed) => current = observed,
                    }
                }
            }
        };
        Ok((
            stream_id,
            AssignedDurableSegment {
                lease_id,
                scope: None,
                shared_issuance,
            },
        ))
    }

    fn assign(
        shard: &mut StreamShard,
        stream_id: u32,
        assigned: AssignedDurableSegment,
    ) -> Result<DurableLogSegment> {
        ensure!(
            shard.insert_assigned(stream_id, assigned),
            "fresh durable stream name is already assigned"
        );
        Ok(DurableLogSegment {
            stream_id,
            lease_id: assigned.lease_id,
        })
    }

    pub(super) fn issue_fresh(&self) -> Result<DurableLogSegment> {
        let (stream_id, assigned) = self.reserve()?;
        Self::assign(&mut *self.shard(stream_id)?, stream_id, assigned)
    }

    /// Replace `old` by a fresh name bound to `scope`. Fresh issuance checks
    /// exhaustion before the old assignment changes; on failure the caller
    /// keeps its complete old lease (a reserved name is burned, never reused).
    pub(super) fn rebind_fresh(
        &self,
        old: DurableLogSegment,
        scope: ControlScope,
    ) -> Result<DurableLogSegment> {
        let (stream_id, mut assigned) = self.reserve()?;
        assigned.scope = Some(scope);
        let (mut old_guard, mut new_guard) = self.shard_pair(old.stream_id, stream_id)?;
        let old_shard = &mut *old_guard;
        ensure!(
            old_shard.owns(old),
            "durable segment lease is stale or foreign"
        );
        let segment = match new_guard.as_deref_mut() {
            Some(new_shard) => Self::assign(new_shard, stream_id, assigned)?,
            None => Self::assign(old_shard, stream_id, assigned)?,
        };
        old_shard.retire_rebound(old.stream_id);
        Ok(segment)
    }
}

std::thread_local! {
    static AUTHORITY: RefCell<(u64, Option<Rc<StreamAuthority>>)> =
        const { RefCell::new((0, None)) };
}

impl TransactionRegionRuntime {
    /// The published authority. Lock-free while this thread's copy is current.
    pub(super) fn stream_authority(&self) -> Result<Rc<StreamAuthority>> {
        let version = self.0.log_streams.version.0.load(Ordering::Acquire);
        let cached = AUTHORITY.with(|cache| {
            let cache = cache.borrow();
            (cache.0 == version).then(|| cache.1.clone()).flatten()
        });
        if let Some(authority) = cached {
            return Ok(authority);
        }
        let registry = self.0.log_segments.lock().map_err(|_| poisoned())?;
        let version = self.0.log_streams.version.0.load(Ordering::Relaxed);
        let authority = Rc::new(registry.published.clone());
        drop(registry);
        AUTHORITY.with(|cache| *cache.borrow_mut() = (version, Some(authority.clone())));
        Ok(authority)
    }

    #[track_caller]
    pub(super) fn lock_log_stream(&self, stream_id: u32) -> Result<MutexGuard<'_, StreamShard>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new(
            crate::runtime::vm::block_region::wait_timer::site(
                "w_rt_log_stream",
                core::panic::Location::caller(),
            ),
        );
        self.0.log_streams.shard(stream_id)
    }

    /// The registry and every shard: excludes every stream operation.
    #[track_caller]
    pub(super) fn lock_log_segments(&self) -> Result<LogSegmentsGuard<'_>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new(
            crate::runtime::vm::block_region::wait_timer::site(
                "w_rt_log_segments",
                core::panic::Location::caller(),
            ),
        );
        let registry = self.0.log_segments.lock().map_err(|_| poisoned())?;
        let streams = &self.0.log_streams;
        let shards = streams
            .shards
            .iter()
            .map(|shard| shard.0.lock().map_err(|_| poisoned()))
            .collect::<Result<Vec<_>>>()?;
        Ok(LogSegmentsGuard {
            registry,
            shards,
            streams,
        })
    }
}

/// The whole registry. Dropping it publishes any authority change.
pub(super) struct LogSegmentsGuard<'a> {
    registry: MutexGuard<'a, DurableLogSegmentRegistry>,
    shards: Vec<MutexGuard<'a, StreamShard>>,
    streams: &'a LogStreams,
}

impl Deref for LogSegmentsGuard<'_> {
    type Target = DurableLogSegmentRegistry;
    fn deref(&self) -> &DurableLogSegmentRegistry {
        &self.registry
    }
}

impl DerefMut for LogSegmentsGuard<'_> {
    fn deref_mut(&mut self) -> &mut DurableLogSegmentRegistry {
        &mut self.registry
    }
}

impl Drop for LogSegmentsGuard<'_> {
    fn drop(&mut self) {
        let current = StreamAuthority {
            has_issuer: self.streams.issuer().is_some(),
            selected_birth_floor: self.registry.selected_birth_floor,
            publication_authority: self.registry.publication_authority.clone(),
            slots: self
                .registry
                .publication_slots
                .iter()
                .map(|slot| Arc::as_ptr(slot) as usize)
                .collect(),
        };
        if current != self.registry.published {
            self.registry.published = current;
            self.streams
                .version
                .0
                .store(next_authority_version(), Ordering::Release);
        }
    }
}

impl LogSegmentsGuard<'_> {
    #[cfg(test)]
    fn shard(&self, stream_id: u32) -> &StreamShard {
        &self.shards[shard_of(stream_id)]
    }

    pub(super) fn shard_mut(&mut self, stream_id: u32) -> &mut StreamShard {
        &mut self.shards[shard_of(stream_id)]
    }

    pub(super) fn shared_issuer(&self) -> Option<&Arc<DurableStreamIssuer>> {
        self.streams.issuer()
    }

    /// Attach the cohort issuer; the caller checked any previous one is it.
    pub(super) fn set_shared_issuer(&mut self, issuer: Arc<DurableStreamIssuer>) {
        let installed = self.streams.issuer.get_or_init(|| issuer.clone());
        debug_assert!(Arc::ptr_eq(installed, &issuer));
    }

    pub(super) fn current_next(&self) -> Result<u32> {
        self.streams.current_next()
    }

    pub(super) fn local_next(&self) -> u32 {
        self.streams.local_next.0.load(Ordering::Acquire)
    }

    pub(super) fn raise_local_next(&self, next: u32) {
        self.streams.raise_local_next(next);
    }

    #[cfg(test)]
    pub(super) fn assigned(&self, stream_id: u32) -> Option<&AssignedDurableSegment> {
        self.shard(stream_id).assigned(stream_id)
    }

    #[cfg(test)]
    pub(super) fn assigned_mut(&mut self, stream_id: u32) -> Option<&mut AssignedDurableSegment> {
        let shard = self.shard_mut(stream_id);
        let index = shard.assigned_index(stream_id)?;
        shard.epoch += 1;
        Some(&mut shard.assigned[index].1)
    }

    #[cfg(test)]
    pub(super) fn owns(&self, segment: DurableLogSegment) -> bool {
        self.shard(segment.stream_id).owns(segment)
    }

    /// Every assignment, ascending by name.
    pub(super) fn assigned_all(&self) -> Vec<(u32, AssignedDurableSegment)> {
        let mut all = self
            .shards
            .iter()
            .flat_map(|shard| shard.assigned.iter().copied())
            .collect::<Vec<_>>();
        all.sort_unstable_by_key(|(stream_id, _)| *stream_id);
        all
    }

    pub(super) fn assigned_len(&self) -> usize {
        self.shards.iter().map(|shard| shard.assigned.len()).sum()
    }

    /// The first assignment strictly after `after`.
    pub(super) fn assigned_after(
        &self,
        after: Option<u32>,
    ) -> Option<(u32, AssignedDurableSegment)> {
        self.shards
            .iter()
            .flat_map(|shard| shard.assigned.iter().copied())
            .filter(|(stream_id, _)| after.is_none_or(|after| *stream_id > after))
            .min_by_key(|(stream_id, _)| *stream_id)
    }

    #[cfg(test)]
    pub(super) fn retired_all(&self) -> BTreeSet<u32> {
        self.shards
            .iter()
            .flat_map(|shard| shard.retired.iter().copied())
            .collect()
    }

    #[cfg(test)]
    pub(super) fn reclaim_on_release_all(&self) -> BTreeSet<u32> {
        self.shards
            .iter()
            .flat_map(|shard| shard.reclaim_on_release.iter().copied())
            .collect()
    }

    pub(super) fn issue_fresh(&mut self) -> Result<DurableLogSegment> {
        let (stream_id, assigned) = self.streams.reserve()?;
        LogStreams::assign(self.shard_mut(stream_id), stream_id, assigned)
    }

    pub(super) fn set_assigned_scope(&mut self, stream_id: u32, scope: ControlScope) {
        self.shard_mut(stream_id).set_assigned_scope(stream_id, scope);
    }

    pub(super) fn invalidate_capture_observation(&mut self) {
        self.registry.observation_epoch += 1;
    }

    /// Changes whenever any assignment or the registry observation does.
    pub(super) fn observation_epoch(&self) -> u64 {
        self.shards
            .iter()
            .fold(self.registry.observation_epoch, |sum, shard| {
                sum.wrapping_add(shard.epoch)
            })
    }
}
