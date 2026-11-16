//! Allocation arenas: fine-grained exclusion for block metadata.
//!
//! The block table is divided into arenas of `blocks_per_arena` aligned
//! blocks, configurable for research (`WASMTIME_TX_ARENA_BLOCKS`, default
//! `DEFAULT_ARENA_BLOCKS`). It must be even: a block-table entry is 32 bytes,
//! so an even count keeps every 64-byte line inside one arena. Every handle
//! of a backing uses the size fixed when its table was created.
//! An arena's metadata (its block-table entries, which share no cache line
//! with another arena's, and the headers of chunks and log blocks inside it)
//! is changed only while holding that arena's lock. The lock is held for one
//! metadata change, never across a transaction, so handles working in
//! different arenas never wait for each other. See
//! `docs/shisoft/2026-11-16-parallel-commit-design.md`.
//!
//! - **Lock**: the holder's handle id, or 0. Reentrant for its holder.
//! - **Version**: bumped by every change. A handle remembers the version it
//!   last saw per arena; on a mismatch it re-reads the arena's durable
//!   entries before relying on its RAM copy.
//! - **Affinity**: the handle that prefers to allocate here, or 0. Advisory:
//!   it keeps handles apart, the lock alone makes changes exclusive.

use crate::prelude::*;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Default blocks per arena: 64 block-table entries, 2 KiB, 32 cache lines.
pub(crate) const DEFAULT_ARENA_BLOCKS: usize = 64;
/// Environment override of the arena size (research configuration).
pub(crate) const ARENA_BLOCKS_ENV: &str = "WASMTIME_TX_ARENA_BLOCKS";
const MAX_ARENA_BLOCKS: usize = 4096;
const SEGMENT_ARENAS: usize = 1024;
const SEGMENTS: usize = 4096;

#[derive(Debug, Default)]
struct ArenaSlot {
    lock: AtomicU64,
    depth: AtomicU64,
    version: AtomicU64,
    affinity: AtomicU64,
}

/// Per-backing arena table, shared by every handle of the backing. Grows by
/// whole segments without a lock (linear-memory regions grow).
#[derive(Debug)]
pub(crate) struct ArenaTable {
    blocks_per_arena: usize,
    segments: Box<[OnceLock<Box<[ArenaSlot]>>]>,
}

impl Default for ArenaTable {
    fn default() -> Self {
        Self::with_blocks_per_arena(configured_arena_blocks())
    }
}

/// The arena size from `ARENA_BLOCKS_ENV`, or the default. An invalid value
/// (odd, zero or too large) falls back to the default.
pub(crate) fn configured_arena_blocks() -> usize {
    std::env::var(ARENA_BLOCKS_ENV)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&blocks| valid_arena_blocks(blocks))
        .unwrap_or(DEFAULT_ARENA_BLOCKS)
}

pub(crate) fn valid_arena_blocks(blocks: usize) -> bool {
    blocks >= 2 && blocks % 2 == 0 && blocks <= MAX_ARENA_BLOCKS
}

impl ArenaTable {
    pub(crate) fn with_blocks_per_arena(blocks_per_arena: usize) -> Self {
        assert!(valid_arena_blocks(blocks_per_arena), "invalid arena size");
        Self {
            blocks_per_arena,
            segments: (0..SEGMENTS).map(|_| OnceLock::new()).collect(),
        }
    }

    pub(crate) fn blocks_per_arena(&self) -> usize {
        self.blocks_per_arena
    }

    pub(crate) fn arena_of(&self, block: usize) -> usize {
        block / self.blocks_per_arena
    }

    pub(crate) fn arena_blocks(&self, arena: usize, num_blocks: usize) -> core::ops::Range<usize> {
        let start = arena * self.blocks_per_arena;
        start.min(num_blocks)..(start + self.blocks_per_arena).min(num_blocks)
    }

    pub(crate) fn arena_count(&self, num_blocks: usize) -> usize {
        num_blocks.div_ceil(self.blocks_per_arena)
    }

    fn slot(&self, arena: usize) -> Result<&ArenaSlot> {
        let segment = self
            .segments
            .get(arena / SEGMENT_ARENAS)
            .context("arena index exceeds the arena table")?
            .get_or_init(|| (0..SEGMENT_ARENAS).map(|_| ArenaSlot::default()).collect());
        Ok(&segment[arena % SEGMENT_ARENAS])
    }

    /// Acquire `arena` for `holder` (nonzero), waiting while another holds it.
    pub(crate) fn lock(&self, arena: usize, holder: u64) -> Result<()> {
        let slot = self.slot(arena)?;
        if slot.lock.load(Ordering::Acquire) == holder {
            slot.depth.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        let mut spins = 0u32;
        while slot
            .lock
            .compare_exchange_weak(0, holder, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spins += 1;
            if spins < 64 {
                core::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
        slot.depth.store(1, Ordering::Relaxed);
        Ok(())
    }

    pub(crate) fn unlock(&self, arena: usize, holder: u64) -> Result<()> {
        let slot = self.slot(arena)?;
        ensure!(
            slot.lock.load(Ordering::Relaxed) == holder,
            "arena {arena} released by a handle that does not hold it"
        );
        if slot.depth.fetch_sub(1, Ordering::Relaxed) == 1 {
            slot.lock.store(0, Ordering::Release);
        }
        Ok(())
    }

    pub(crate) fn holds(&self, arena: usize, holder: u64) -> Result<bool> {
        Ok(self.slot(arena)?.lock.load(Ordering::Acquire) == holder)
    }

    pub(crate) fn version(&self, arena: usize) -> Result<u64> {
        Ok(self.slot(arena)?.version.load(Ordering::Acquire))
    }

    /// Record a change made under the arena's lock; returns the new version.
    pub(crate) fn bump(&self, arena: usize) -> Result<u64> {
        Ok(self.slot(arena)?.version.fetch_add(1, Ordering::AcqRel) + 1)
    }

    /// Claim affinity of an arena nobody prefers yet.
    pub(crate) fn claim_affinity(&self, arena: usize, holder: u64) -> Result<bool> {
        Ok(self
            .slot(arena)?
            .affinity
            .compare_exchange(0, holder, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok())
    }

    pub(crate) fn release_affinity(&self, arena: usize, holder: u64) {
        if let Ok(slot) = self.slot(arena) {
            let _ = slot.affinity.compare_exchange(
                holder,
                0,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
        }
    }

    pub(crate) fn affinity(&self, arena: usize) -> Result<u64> {
        Ok(self.slot(arena)?.affinity.load(Ordering::Acquire))
    }
}

/// Per-file counters indexed by granule, shared by every handle of a
/// linear-memory backing. Lock-free; grows by whole segments.
#[derive(Debug)]
pub(crate) struct SharedCounters {
    segments: Box<[OnceLock<Box<[AtomicU64]>>]>,
}

impl Default for SharedCounters {
    fn default() -> Self {
        Self {
            segments: (0..SEGMENTS).map(|_| OnceLock::new()).collect(),
        }
    }
}

impl SharedCounters {
    const PER_SEGMENT: usize = 1 << 14;

    fn counter(&self, index: usize) -> Result<&AtomicU64> {
        let segment = self
            .segments
            .get(index / Self::PER_SEGMENT)
            .context("shared counter index out of range")?
            .get_or_init(|| (0..Self::PER_SEGMENT).map(|_| AtomicU64::new(0)).collect());
        Ok(&segment[index % Self::PER_SEGMENT])
    }

    pub(crate) fn load(&self, index: usize) -> Result<u64> {
        Ok(self.counter(index)?.load(Ordering::Acquire))
    }

    /// Advance to one above both the current value and `at_least`, and
    /// return the new value.
    pub(crate) fn advance(&self, index: usize, at_least: u64) -> Result<u64> {
        let counter = self.counter(index)?;
        let mut current = counter.load(Ordering::Acquire);
        loop {
            let next = current
                .max(at_least)
                .checked_add(1)
                .context("shared counter overflow")?;
            match counter.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Ok(next),
                Err(actual) => current = actual,
            }
        }
    }
}

/// Per-file change counters for streams, shared by every handle of a backing.
/// A handle bumps a stream's slot whenever it changes that stream's durable
/// metadata or chunk headers; a handle that finds a slot moved by someone
/// else refreshes before it touches the stream. Streams hash into a fixed
/// table, so a collision only costs a spurious refresh. Lock-free.
#[derive(Debug)]
pub(crate) struct StreamVersions {
    slots: Box<[AtomicU64]>,
}

impl Default for StreamVersions {
    fn default() -> Self {
        Self {
            slots: (0..Self::SLOTS).map(|_| AtomicU64::new(0)).collect(),
        }
    }
}

impl StreamVersions {
    pub(crate) const SLOTS: usize = 1 << 12;

    pub(crate) fn slot(stream: u32) -> usize {
        (u64::from(stream).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 52) as usize
    }

    pub(crate) fn load(&self, slot: usize) -> u64 {
        self.slots[slot].load(Ordering::Acquire)
    }

    /// Bump `slot` and return its value before the bump.
    pub(crate) fn bump(&self, slot: usize) -> u64 {
        self.slots[slot].fetch_add(1, Ordering::AcqRel)
    }
}

/// Admission of commit operations against exclusive maintenance on one
/// backing. A commit operation registers on its thread's stripe (no shared
/// lock, no shared cache line in the common case); maintenance raises the
/// drain flag, waits until every admitted operation has left, and holds new
/// ones off until it is done. This replaces the exclusion commits used to get
/// from the file's operation lock.
#[derive(Debug)]
pub(crate) struct CommitGate {
    draining: AtomicU64,
    stripes: Box<[PaddedCounter]>,
}

#[derive(Debug, Default)]
#[repr(align(128))]
struct PaddedCounter(AtomicU64);

impl Default for CommitGate {
    fn default() -> Self {
        Self {
            draining: AtomicU64::new(0),
            stripes: (0..Self::STRIPES).map(|_| PaddedCounter::default()).collect(),
        }
    }
}

std::thread_local! {
    static THREAD_TOKEN: u8 = const { 0 };
    /// Commit admissions this thread holds (on any gate).
    static ADMITTED: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}

fn thread_token() -> u64 {
    THREAD_TOKEN.with(|token| token as *const u8 as u64)
}

/// How long maintenance waits for admitted commits before proceeding anyway
/// (and letting its own quiescence checks report the conflict).
const DRAIN_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

impl CommitGate {
    const STRIPES: usize = 64;

    fn stripe(&self) -> &AtomicU64 {
        let index = (thread_token().wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as usize;
        &self.stripes[index % Self::STRIPES].0
    }

    /// Admit one commit operation; waits while maintenance runs on another
    /// thread. Nested admissions and the draining thread pass straight in.
    pub(crate) fn admit(self: &std::sync::Arc<Self>) -> CommitAdmission {
        let me = thread_token();
        loop {
            self.stripe().fetch_add(1, Ordering::SeqCst);
            let draining = self.draining.load(Ordering::SeqCst);
            if draining == 0 || draining == me || ADMITTED.with(|a| a.get()) > 0 {
                ADMITTED.with(|a| a.set(a.get() + 1));
                return CommitAdmission { gate: self.clone() };
            }
            self.stripe().fetch_sub(1, Ordering::SeqCst);
            while self.draining.load(Ordering::SeqCst) != 0 {
                std::thread::yield_now();
            }
        }
    }

    fn admitted(&self) -> u64 {
        self.stripes.iter().map(|s| s.0.load(Ordering::SeqCst)).sum()
    }

    /// Exclusive maintenance: stop new commit operations and wait for the
    /// admitted ones (other than this thread's own) to finish.
    pub(crate) fn drain(self: &std::sync::Arc<Self>) -> CommitDrain {
        let me = thread_token();
        if self.draining.load(Ordering::SeqCst) == me {
            return CommitDrain { gate: None };
        }
        let deadline = std::time::Instant::now() + DRAIN_WAIT;
        while self
            .draining
            .compare_exchange(0, me, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            if std::time::Instant::now() > deadline {
                // Another drainer is stuck on this thread's admissions.
                return CommitDrain { gate: None };
            }
            std::thread::yield_now();
        }
        let own = ADMITTED.with(|a| a.get());
        while self.admitted() > own && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        CommitDrain {
            gate: Some(self.clone()),
        }
    }
}

/// One admitted commit operation; leaves on drop.
pub(crate) struct CommitAdmission {
    gate: std::sync::Arc<CommitGate>,
}

impl Drop for CommitAdmission {
    fn drop(&mut self) {
        self.gate.stripe().fetch_sub(1, Ordering::SeqCst);
        ADMITTED.with(|a| a.set(a.get() - 1));
    }
}

/// Maintenance holding commits off; reopens the gate on drop.
pub(crate) struct CommitDrain {
    gate: Option<std::sync::Arc<CommitGate>>,
}

impl Drop for CommitDrain {
    fn drop(&mut self) {
        if let Some(gate) = &self.gate {
            gate.draining.store(0, Ordering::SeqCst);
        }
    }
}

/// Holds a contiguous run of arenas locked; unlocks on drop.
pub(crate) struct ArenaGuard {
    table: std::sync::Arc<ArenaTable>,
    holder: u64,
    arenas: core::ops::Range<usize>,
}

impl ArenaGuard {
    /// Lock `arenas` in increasing order (the order every holder uses).
    pub(crate) fn lock(
        table: &std::sync::Arc<ArenaTable>,
        holder: u64,
        arenas: core::ops::Range<usize>,
    ) -> Result<Self> {
        for (done, arena) in arenas.clone().enumerate() {
            if let Err(error) = table.lock(arena, holder) {
                for locked in arenas.start..arenas.start + done {
                    let _ = table.unlock(locked, holder);
                }
                return Err(error);
            }
        }
        Ok(Self {
            table: table.clone(),
            holder,
            arenas,
        })
    }

    pub(crate) fn arenas(&self) -> core::ops::Range<usize> {
        self.arenas.clone()
    }
}

impl Drop for ArenaGuard {
    fn drop(&mut self) {
        for arena in self.arenas.clone().rev() {
            let _ = self.table.unlock(arena, self.holder);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn arena_lock_is_exclusive_and_reentrant() -> Result<()> {
        let table = Arc::new(ArenaTable::default());
        table.lock(3, 7)?;
        table.lock(3, 7)?;
        assert!(table.holds(3, 7)?);
        table.unlock(3, 7)?;
        assert!(table.holds(3, 7)?);
        table.unlock(3, 7)?;
        assert!(!table.holds(3, 7)?);
        let counter = Arc::new(AtomicU64::new(0));
        let threads = (1..=4u64)
            .map(|holder| {
                let (table, counter) = (table.clone(), counter.clone());
                std::thread::spawn(move || {
                    for _ in 0..2000 {
                        let _guard = ArenaGuard::lock(&table, holder, 5..7).unwrap();
                        let seen = counter.load(Ordering::Relaxed);
                        counter.store(seen + 1, Ordering::Relaxed);
                    }
                })
            })
            .collect::<Vec<_>>();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(counter.load(Ordering::Relaxed), 8000);
        Ok(())
    }

    #[test]
    fn shared_counters_advance_above_both() -> Result<()> {
        let counters = SharedCounters::default();
        assert_eq!(counters.advance(5, 0)?, 1);
        assert_eq!(counters.advance(5, 10)?, 11);
        assert_eq!(counters.advance(5, 3)?, 12);
        assert_eq!(counters.load(5)?, 12);
        assert_eq!(counters.load(70_000)?, 0);
        Ok(())
    }

    #[test]
    fn affinity_is_claimed_once() -> Result<()> {
        let table = ArenaTable::default();
        assert!(table.claim_affinity(9, 1)?);
        assert!(!table.claim_affinity(9, 2)?);
        table.release_affinity(9, 2);
        assert_eq!(table.affinity(9)?, 1);
        table.release_affinity(9, 1);
        assert!(table.claim_affinity(9, 2)?);
        Ok(())
    }

    #[test]
    fn arena_ranges() {
        let table = ArenaTable::with_blocks_per_arena(64);
        assert_eq!(table.arena_of(130), 2);
        assert_eq!(table.arena_blocks(1, 100), 64..100);
        assert_eq!(table.arena_count(129), 3);
        let pairs = ArenaTable::with_blocks_per_arena(2);
        assert_eq!(pairs.arena_of(5), 2);
        assert_eq!(pairs.arena_blocks(2, 100), 4..6);
    }

    #[test]
    fn arena_size_must_keep_cache_lines_whole() {
        assert!(valid_arena_blocks(2) && valid_arena_blocks(16) && valid_arena_blocks(64));
        assert!(!valid_arena_blocks(0) && !valid_arena_blocks(1) && !valid_arena_blocks(3));
        assert!(!valid_arena_blocks(8192));
    }
}
