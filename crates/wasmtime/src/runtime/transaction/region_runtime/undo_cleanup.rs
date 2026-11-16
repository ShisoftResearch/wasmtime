//! Deferred linear-undo cleanup, sharded by stream.
//!
//! Every per-commit operation names one stream, and streams are issued per
//! transaction, so concurrent commits lock different shards. Two padded
//! counters answer the per-commit questions about the whole map (is any
//! entry pending, is any unclaimed) without locking. Each counter changes
//! under the shard lock, rising before an entry it counts appears and falling
//! only after the entry has gone, so a lock-free read never undercounts.
//! Whole-map operations take every shard in ascending order.
use super::*;
use std::sync::atomic::AtomicUsize;

const SHARDS: usize = 64;

#[derive(Debug, Default)]
#[repr(align(128))]
struct Padded<T>(T);

type CleanupMap = BTreeMap<u32, DeferredLinearUndoCleanup>;

#[derive(Debug)]
pub(super) struct DeferredCleanupShards {
    shards: [Padded<Mutex<CleanupMap>>; SHARDS],
    entries: Padded<AtomicUsize>,
    unclaimed: Padded<AtomicUsize>,
}

impl Default for DeferredCleanupShards {
    fn default() -> Self {
        Self {
            shards: core::array::from_fn(|_| Padded::default()),
            entries: Padded::default(),
            unclaimed: Padded::default(),
        }
    }
}

fn shard_of(stream_id: u32) -> usize {
    stream_id as usize % SHARDS
}

fn poisoned() -> crate::Error {
    crate::format_err!("deferred linear undo cleanup lock poisoned")
}

impl DeferredCleanupShards {
    pub(super) fn stream(&self, stream_id: u32) -> Result<CleanupShard<'_>> {
        Ok(CleanupShard {
            map: self.shards[shard_of(stream_id)]
                .0
                .lock()
                .map_err(|_| poisoned())?,
            owner: self,
        })
    }

    /// Every shard, ascending: excludes every cleanup operation.
    pub(super) fn all(&self) -> Result<Vec<MutexGuard<'_, CleanupMap>>> {
        self.shards
            .iter()
            .map(|shard| shard.0.lock().map_err(|_| poisoned()))
            .collect()
    }

    /// False only if no entry is pending.
    pub(super) fn may_have_entries(&self) -> bool {
        self.entries.0.load(Ordering::Acquire) != 0
    }

    /// Streams with an unclaimed entry of `durable_log`, ascending. Each shard
    /// is read under its own lock; an entry changing meanwhile is found or
    /// missed as by a sweep just before or after it.
    pub(super) fn unclaimed_streams(
        &self,
        durable_log: &DurableLogCleanupIdentity,
    ) -> Result<Vec<u32>> {
        if self.unclaimed.0.load(Ordering::Acquire) == 0 {
            return Ok(Vec::new());
        }
        let mut streams = Vec::new();
        for shard in &self.shards {
            let map = shard.0.lock().map_err(|_| poisoned())?;
            streams.extend(map.iter().filter_map(|(stream_id, cleanup)| {
                (&cleanup.durable_log == durable_log && !cleanup.claimed).then_some(*stream_id)
            }));
        }
        streams.sort_unstable();
        Ok(streams)
    }
}

/// One stream's shard; every change goes through here to keep the counters.
pub(super) struct CleanupShard<'a> {
    map: MutexGuard<'a, CleanupMap>,
    owner: &'a DeferredCleanupShards,
}

impl CleanupShard<'_> {
    pub(super) fn get(&self, stream_id: u32) -> Option<&DeferredLinearUndoCleanup> {
        self.map.get(&stream_id)
    }

    pub(super) fn set_claimed(&mut self, stream_id: u32, claimed: bool) {
        let Some(entry) = self.map.get_mut(&stream_id) else {
            return;
        };
        match (entry.claimed, claimed) {
            (true, false) => {
                self.owner.unclaimed.0.fetch_add(1, Ordering::AcqRel);
                entry.claimed = false;
            }
            (false, true) => {
                entry.claimed = true;
                self.owner.unclaimed.0.fetch_sub(1, Ordering::AcqRel);
            }
            _ => {}
        }
    }

    pub(super) fn insert(&mut self, stream_id: u32, cleanup: DeferredLinearUndoCleanup) {
        debug_assert!(!self.map.contains_key(&stream_id));
        self.owner.entries.0.fetch_add(1, Ordering::AcqRel);
        if !cleanup.claimed {
            self.owner.unclaimed.0.fetch_add(1, Ordering::AcqRel);
        }
        self.map.insert(stream_id, cleanup);
    }

    /// Add chunks to an existing entry.
    pub(super) fn extend(
        &mut self,
        stream_id: u32,
        chunks: BTreeSet<LinearUndoChunkId>,
    ) -> Option<()> {
        self.map.get_mut(&stream_id)?.chunks.extend(chunks);
        Some(())
    }

    /// Remove `chunk`; `true` if that emptied and removed the entry.
    pub(super) fn remove_chunk(&mut self, stream_id: u32, chunk: &LinearUndoChunkId) -> bool {
        let Some(entry) = self.map.get_mut(&stream_id) else {
            return false;
        };
        if !entry.chunks.remove(chunk) || !entry.chunks.is_empty() {
            return false;
        }
        let removed = self.map.remove(&stream_id).expect("entry just found");
        if !removed.claimed {
            self.owner.unclaimed.0.fetch_sub(1, Ordering::AcqRel);
        }
        self.owner.entries.0.fetch_sub(1, Ordering::AcqRel);
        true
    }
}
