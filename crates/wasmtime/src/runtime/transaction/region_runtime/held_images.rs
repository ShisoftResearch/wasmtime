//! Held image streams: the image chunks a Store's stream keeps live across
//! commits.
//!
//! A commit that logs only undo or redo images keeps its stream lease, so the
//! next commit appends its images to the same log block and image chunk
//! (`TransactionState::finish_commit_lp_cleanup`). The chunks are retired
//! when the stream ends, not after every commit. Until then they are
//! registered here, region-wide, because two other parties must see them:
//!
//! - Block retirement under Redo. Recovery replays the newest committed image
//!   of a granule if its body is live. A live body of an older image, in a
//!   stream still held elsewhere, would be replayed once the log block holding
//!   the newer image is retired. Every registration carries a birth stamp,
//!   taken before the registering commit unlocks its granules, and every ended
//!   stream gets a close stamp from the same clock: a block may be retired
//!   only once no registration is older than its close
//!   (`held_born_before`). Any image older than one in that block was
//!   committed, under the granule's lock, before the block closed.
//! - Takers. An idle registration (its owner is between transactions) may be
//!   retired by anyone: block retirement held back by it, the moving GC that
//!   needs every image body retired. Taking runs under the registry lock, so
//!   the owner's next transaction, which marks the registration busy before
//!   its first durable effect (`mark_busy`), either sees it gone and appends
//!   to a fresh chunk, or keeps it from being taken while its uncommitted
//!   images share the chunk.
//!
//! - Install groups under Redo. A commit whose object images wait for a
//!   delayed install keeps its image chunks live until its owner retires
//!   them after the last image is installed or superseded
//!   (`TransactionState::poll_redo_retirements`). Those are older images too,
//!   so they hold blocks back the same way: each group takes a birth stamp
//!   from the same clock before its commit point, and a block is retired only
//!   once no group born before its close is outstanding
//!   (`InstallGroupBirths`). The guard used to hold every block back while
//!   any group of the region was outstanding, which under MVCC Redo (every
//!   commit defers) left almost no moment to retire anything.
//!
//! Checked by `docs/shisoft/logging-retirement-model/held_streams.py` (the
//! guards; `--mvcc` for the install groups under MVCC) and
//! `tests/transaction_gc_tla/worker_stream_lease` (the lease).
use super::*;
use std::sync::atomic::AtomicUsize;

/// No birth: the slot holds no outstanding install group.
const NO_BIRTH: u64 = u64::MAX;

/// One Store's install-group births, read lock-free by every retirer. Only
/// its owner writes it.
#[derive(Debug)]
pub(crate) struct InstallBirthSlot {
    /// Birth of the active commit's install group, stamped before its commit
    /// point and kept until its chunks are retired or handed to a deferred
    /// group (`deferred` is lowered first, so the birth never leaves the
    /// slot in between).
    active: AtomicU64,
    /// The oldest birth among the Store's deferred groups whose chunks are
    /// not yet retired.
    deferred: AtomicU64,
}

impl InstallBirthSlot {
    fn new() -> Self {
        Self {
            active: AtomicU64::new(NO_BIRTH),
            deferred: AtomicU64::new(NO_BIRTH),
        }
    }

    fn oldest(&self) -> u64 {
        self.active
            .load(Ordering::Acquire)
            .min(self.deferred.load(Ordering::Acquire))
    }

    fn is_empty(&self) -> bool {
        self.oldest() == NO_BIRTH
    }

    /// The active commit's group is born: `birth` was just stamped.
    pub(crate) fn set_active(&self, birth: u64) {
        self.active.store(birth, Ordering::Release);
    }

    /// The active commit's group is done with (its chunks retired or handed
    /// to a deferred group, or it aborted before its commit point).
    pub(crate) fn clear_active(&self) {
        self.active.store(NO_BIRTH, Ordering::Release);
    }

    /// The active birth, if a commit's group holds one.
    pub(crate) fn active(&self) -> Option<u64> {
        let birth = self.active.load(Ordering::Acquire);
        (birth != NO_BIRTH).then_some(birth)
    }

    /// The oldest birth of the owner's deferred groups (`None`: none). Lowering
    /// it is ordered before whatever the owner does next, so a retirer that
    /// sees the owner's later steps sees it too.
    pub(crate) fn set_deferred(&self, oldest: Option<u64>) {
        self.deferred
            .store(oldest.unwrap_or(NO_BIRTH), Ordering::Release);
    }
}

/// The install-group birth slots of the Stores of a region.
///
/// Why a slot per Store and not a registry entry per group: under MVCC Redo
/// every object commit has a group, so a shared lock per commit would be one
/// more convoy. A slot is written only by its owner (two plain stores per
/// commit) and scanned by a retirer under a read lock; the write lock is
/// taken only when a Store attaches or leaves.
#[derive(Debug, Default)]
pub(super) struct InstallGroupBirths {
    slots: RwLock<Vec<Arc<InstallBirthSlot>>>,
}

impl InstallGroupBirths {
    /// A slot for a Store. Slots whose Store is gone (only this registry
    /// holds them) go here once empty; one that still holds a birth stays,
    /// as the old gauge stayed counted: its chunks are live and only
    /// recovery (whose reset clears the slots) settles them.
    fn register(&self) -> Arc<InstallBirthSlot> {
        let slot = Arc::new(InstallBirthSlot::new());
        let mut slots = self.slots.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        slots.retain(|other| Arc::strong_count(other) > 1 || !other.is_empty());
        slots.push(slot.clone());
        slot
    }

    fn born_before(&self, close: u64) -> bool {
        self.slots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|slot| slot.oldest() < close)
    }

    /// The home store was reset (recovery admission): the groups of the old
    /// storage never complete, and reopen's leftover guard covers their
    /// chunks, as for the old gauge. Slots of Stores that left go.
    fn reset(&self) {
        let mut slots = self.slots.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        for slot in slots.iter() {
            slot.clear_active();
            slot.set_deferred(None);
        }
        slots.retain(|slot| Arc::strong_count(slot) > 1);
    }
}

#[derive(Debug)]
struct HeldImageStream {
    /// Stamp taken when the stream first held images.
    birth: u64,
    /// The owner is in a transaction that may append to these chunks.
    busy: bool,
    durable_log: DurableLogCleanupIdentity,
    chunks: BTreeSet<LinearUndoChunkId>,
}

#[derive(Debug, Default)]
pub(super) struct HeldImageStreams {
    streams: Mutex<BTreeMap<u32, HeldImageStream>>,
    /// Registrations; rises before one appears and falls after it is gone,
    /// so a lock-free zero means none.
    count: AtomicUsize,
    /// Birth and close stamps.
    clock: AtomicU64,
    /// Install-group births (Redo), on the same clock.
    install_births: InstallGroupBirths,
}

fn poisoned() -> crate::Error {
    crate::format_err!("held image stream registry lock poisoned")
}

impl HeldImageStreams {
    fn lock(&self) -> Result<MutexGuard<'_, BTreeMap<u32, HeldImageStream>>> {
        self.streams.lock().map_err(|_| poisoned())
    }

    pub(super) fn stamp(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::AcqRel)
    }

    /// Register (or extend) `stream`'s held chunks and mark it idle.
    pub(super) fn hold(
        &self,
        stream: u32,
        durable_log: &DurableLogCleanupIdentity,
        chunks: &BTreeSet<LinearUndoChunkId>,
    ) -> Result<()> {
        let mut streams = self.lock()?;
        match streams.get_mut(&stream) {
            Some(held) => {
                ensure!(
                    &held.durable_log == durable_log,
                    "held image stream belongs to a different durable log"
                );
                held.chunks.extend(chunks.iter().copied());
                held.busy = false;
            }
            None => {
                self.count.fetch_add(1, Ordering::AcqRel);
                streams.insert(
                    stream,
                    HeldImageStream {
                        birth: self.stamp(),
                        busy: false,
                        durable_log: durable_log.clone(),
                        chunks: chunks.clone(),
                    },
                );
            }
        }
        Ok(())
    }

    /// Mark `stream` busy for its owner's transaction; false if it was taken
    /// (or never registered).
    pub(super) fn mark_busy(&self, stream: u32) -> Result<bool> {
        Ok(self.lock()?.get_mut(&stream).map(|held| held.busy = true).is_some())
    }

    pub(super) fn chunks(&self, stream: u32) -> Result<BTreeSet<LinearUndoChunkId>> {
        Ok(self
            .lock()?
            .get(&stream)
            .map(|held| held.chunks.clone())
            .unwrap_or_default())
    }

    pub(super) fn remove(&self, stream: u32) -> Result<()> {
        if self.lock()?.remove(&stream).is_some() {
            self.count.fetch_sub(1, Ordering::AcqRel);
        }
        Ok(())
    }

    pub(super) fn any(&self) -> bool {
        self.count.load(Ordering::Acquire) != 0
    }

    pub(super) fn register_install_birth_slot(&self) -> Arc<InstallBirthSlot> {
        self.install_births.register()
    }

    pub(super) fn install_groups_born_before(&self, close: u64) -> bool {
        self.install_births.born_before(close)
    }

    pub(super) fn reset_install_births(&self) {
        self.install_births.reset()
    }

    /// The birth of `stream`'s registration, if it is registered.
    pub(super) fn birth(&self, stream: u32) -> Result<Option<u64>> {
        Ok(self.lock()?.get(&stream).map(|held| held.birth))
    }

    /// Whether a registration was born before `close`.
    pub(super) fn born_before(&self, close: u64) -> Result<bool> {
        if !self.any() {
            return Ok(false);
        }
        Ok(self.lock()?.values().any(|held| held.birth < close))
    }

    /// Retire the chunks of every idle registration of `durable_log` (born
    /// before `close`, if given; only `only`'s, if given) with `retire`, under the registry lock, and
    /// remove each registration whose chunks all retired. Returns how many
    /// were removed.
    pub(super) fn take_idle(
        &self,
        durable_log: &DurableLogCleanupIdentity,
        close: Option<u64>,
        only: Option<u32>,
        retire: &mut dyn FnMut(LinearUndoChunkId) -> bool,
    ) -> Result<usize> {
        if !self.any() {
            return Ok(0);
        }
        let mut streams = self.lock()?;
        let mut taken = Vec::new();
        for (&stream, held) in streams.iter_mut() {
            if held.busy
                || only.is_some_and(|only| only != stream)
                || &held.durable_log != durable_log
                || close.is_some_and(|close| held.birth >= close)
            {
                continue;
            }
            held.chunks.retain(|&chunk| !retire(chunk));
            if held.chunks.is_empty() {
                taken.push(stream);
            }
        }
        for stream in &taken {
            streams.remove(stream);
            self.count.fetch_sub(1, Ordering::AcqRel);
        }
        Ok(taken.len())
    }

    #[cfg(test)]
    pub(super) fn snapshot(&self) -> Result<Vec<(u32, u64, bool, usize)>> {
        Ok(self
            .lock()?
            .iter()
            .map(|(&stream, held)| (stream, held.birth, held.busy, held.chunks.len()))
            .collect())
    }
}
