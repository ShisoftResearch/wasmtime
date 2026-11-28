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
//! Checked by `docs/shisoft/logging-retirement-model/held_streams.py` (the
//! guards) and `tests/transaction_gc_tla/worker_stream_lease` (the lease).
use super::*;
use std::sync::atomic::AtomicUsize;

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
