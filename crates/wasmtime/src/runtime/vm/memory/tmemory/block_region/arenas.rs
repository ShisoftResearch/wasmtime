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

/// One cache-line pair per arena, so handles working in neighbouring arenas
/// never bounce a line between them.
#[derive(Debug, Default)]
#[repr(align(128))]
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
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new("w_arena");
        #[cfg(test)]
        let _long = contention::LongWait::new();
        let slot = self.slot(arena)?;
        if slot.lock.load(Ordering::Acquire) == holder {
            slot.depth.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        let mut spins = 0u32;
        let mut stall = None;
        #[cfg(test)]
        let mut noted = false;
        while slot
            .lock
            .compare_exchange_weak(0, holder, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spins += 1;
            #[cfg(test)]
            if !noted {
                noted = true;
                contention::note(arena);
            }
            if spins < 64 {
                core::hint::spin_loop();
            } else {
                std::thread::yield_now();
                if spins % 4096 == 0 {
                    report_stall(&mut stall, || {
                        format!(
                            "arena {arena} wanted by {holder}, held by {} depth {}",
                            slot.lock.load(Ordering::Relaxed),
                            slot.depth.load(Ordering::Relaxed)
                        )
                    });
                }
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
/// table; each slot holds the last stream to bump it (high 32 bits) and a
/// counter (low 32 bits) that only grows, so a handle can tell its own stream's
/// changes from another stream's collision (see
/// `refresh_if_stream_changed`). Lock-free.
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
    pub(crate) const SLOTS: usize = 1 << 14;

    pub(crate) fn slot(stream: u32) -> usize {
        (u64::from(stream).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 50) as usize
    }

    /// The stream that last bumped a slot value.
    pub(crate) fn tag(value: u64) -> u32 {
        (value >> 32) as u32
    }

    pub(crate) fn load(&self, slot: usize) -> u64 {
        self.slots[slot].load(Ordering::Acquire)
    }

    /// Bump `stream`'s slot; return its values before and after.
    pub(crate) fn bump(&self, stream: u32) -> (u64, u64) {
        let counter = &self.slots[Self::slot(stream)];
        let mut current = counter.load(Ordering::Acquire);
        loop {
            let next = (u64::from(stream) << 32) | u64::from((current as u32).wrapping_add(1));
            match counter.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return (current, next),
                Err(actual) => current = actual,
            }
        }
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

/// A value on cache lines of its own.
#[derive(Debug, Default)]
#[repr(align(128))]
pub(crate) struct CachePadded<T>(pub(crate) T);

impl<T> core::ops::Deref for CachePadded<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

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

/// Test-build diagnostics: how often each arena's lock was found held.
#[cfg(test)]
pub(crate) mod contention {
    use crate::prelude::*;
    use core::sync::atomic::{AtomicU64, Ordering};
    const SLOTS: usize = 4096;
    static COUNTS: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
    pub(super) fn note(arena: usize) {
        COUNTS[arena % SLOTS].fetch_add(1, Ordering::Relaxed);
    }
    static LONG: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    /// Times an acquisition; buckets: >1 µs, >10 µs, >100 µs, >1 ms.
    pub(super) struct LongWait(std::time::Instant);
    impl LongWait {
        pub(super) fn new() -> Self {
            Self(std::time::Instant::now())
        }
    }
    impl Drop for LongWait {
        fn drop(&mut self) {
            let nanos = self.0.elapsed().as_nanos();
            for (bucket, limit) in [1_000u128, 10_000, 100_000, 1_000_000].iter().enumerate() {
                if nanos > *limit {
                    LONG[bucket].fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
    pub(crate) fn take_long() -> [u64; 4] {
        core::array::from_fn(|i| LONG[i].swap(0, Ordering::Relaxed))
    }
    /// The most contended arenas (arena, count), then reset.
    pub(crate) fn take_top(n: usize) -> Vec<(usize, u64)> {
        let mut all: Vec<_> = COUNTS
            .iter()
            .enumerate()
            .map(|(arena, count)| (arena, count.swap(0, Ordering::Relaxed)))
            .filter(|(_, count)| *count > 0)
            .collect();
        all.sort_by(|a, b| b.1.cmp(&a.1));
        all.truncate(n);
        all
    }
}

/// Diagnostics: a wait that lasts over ten seconds prints where it is
/// (once per wait), so a livelock shows itself instead of spinning silently.
fn report_stall(started: &mut Option<std::time::Instant>, what: impl FnOnce() -> String) {
    if !cfg!(test) {
        return;
    }
    let now = std::time::Instant::now();
    match started {
        None => *started = Some(now),
        Some(at) if now.duration_since(*at) > std::time::Duration::from_secs(10) => {
            eprintln!(
                "STALL {:?}: {}\n{}",
                std::thread::current().name(),
                what(),
                std::backtrace::Backtrace::force_capture()
            );
            *started = Some(now + std::time::Duration::from_secs(3600));
        }
        Some(_) => {}
    }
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
    pub(crate) fn admit(handle: &std::sync::Arc<HandleRef<Self>>) -> CommitAdmission {
        let this: &Self = handle;
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new("w_gate");
        let me = thread_token();
        loop {
            this.stripe().fetch_add(1, Ordering::SeqCst);
            let draining = this.draining.load(Ordering::SeqCst);
            if draining == 0 || draining == me || ADMITTED.with(|a| a.get()) > 0 {
                ADMITTED.with(|a| a.set(a.get() + 1));
                return CommitAdmission {
                    gate: handle.clone(),
                };
            }
            this.stripe().fetch_sub(1, Ordering::SeqCst);
            let mut stall = None;
            while this.draining.load(Ordering::SeqCst) != 0 {
                std::thread::yield_now();
                report_stall(&mut stall, || {
                    format!("commit admission waits on drainer {}", this.draining.load(Ordering::Relaxed))
                });
            }
        }
    }

    fn admitted(&self) -> u64 {
        self.stripes.iter().map(|s| s.0.load(Ordering::SeqCst)).sum()
    }

    /// Exclusive maintenance: stop new commit operations and wait for the
    /// admitted ones (other than this thread's own) to finish.
    pub(crate) fn drain(handle: &std::sync::Arc<HandleRef<Self>>) -> CommitDrain {
        let this: &Self = handle;
        let me = thread_token();
        if this.draining.load(Ordering::SeqCst) == me {
            return CommitDrain { gate: None };
        }
        let deadline = std::time::Instant::now() + DRAIN_WAIT;
        while this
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
        let mut stall = None;
        while this.admitted() > own && std::time::Instant::now() < deadline {
            std::thread::yield_now();
            report_stall(&mut stall, || {
                format!("drain waits: {} admitted, {own} own", this.admitted())
            });
        }
        CommitDrain {
            gate: Some(handle.clone()),
        }
    }
}

/// One admitted commit operation; leaves on drop.
pub(crate) struct CommitAdmission {
    gate: std::sync::Arc<HandleRef<CommitGate>>,
}

impl Drop for CommitAdmission {
    fn drop(&mut self) {
        self.gate.stripe().fetch_sub(1, Ordering::SeqCst);
        ADMITTED.with(|a| a.set(a.get() - 1));
    }
}

/// Maintenance holding commits off; reopens the gate on drop.
pub(crate) struct CommitDrain {
    gate: Option<std::sync::Arc<HandleRef<CommitGate>>>,
}

impl Drop for CommitDrain {
    fn drop(&mut self) {
        if let Some(gate) = &self.gate {
            gate.draining.store(0, Ordering::SeqCst);
        }
    }
}

/// A counter split over padded per-thread stripes, so threads counting on
/// one backing never share a cache line. Readers sum the stripes.
#[derive(Debug)]
pub(crate) struct StripedCounter {
    stripes: Box<[PaddedCounter]>,
}

impl Default for StripedCounter {
    fn default() -> Self {
        Self {
            stripes: (0..CommitGate::STRIPES).map(|_| PaddedCounter::default()).collect(),
        }
    }
}

impl StripedCounter {
    /// This thread's stripe.
    pub(crate) fn stripe() -> usize {
        (thread_token().wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as usize % CommitGate::STRIPES
    }
    pub(crate) fn increment(&self, stripe: usize) {
        self.stripes[stripe].0.fetch_add(1, Ordering::SeqCst);
    }
    pub(crate) fn decrement(&self, stripe: usize) {
        self.stripes[stripe].0.fetch_sub(1, Ordering::SeqCst);
    }
    pub(crate) fn sum(&self) -> u64 {
        self.stripes.iter().map(|s| s.0.load(Ordering::SeqCst)).sum()
    }
}

/// A handle's own reference to per-backing shared state. Guards clone this
/// per-handle Arc, whose count stays in that worker's cache, instead of the
/// backing's Arc that every worker shares (its count would bounce between
/// cores on every lock and admission).
#[derive(Debug)]
pub(crate) struct HandleRef<T>(std::sync::Arc<T>);

impl<T> HandleRef<T> {
    pub(crate) fn new(shared: std::sync::Arc<T>) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self(shared))
    }
}

impl<T> core::ops::Deref for HandleRef<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

/// Holds a contiguous run of arenas locked; unlocks on drop.
pub(crate) struct ArenaGuard {
    table: std::sync::Arc<HandleRef<ArenaTable>>,
    holder: u64,
    arenas: core::ops::Range<usize>,
}

impl ArenaGuard {
    /// Lock `arenas` in increasing order (the order every holder uses).
    pub(crate) fn lock(
        table: &std::sync::Arc<HandleRef<ArenaTable>>,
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
        let table = HandleRef::new(Arc::new(ArenaTable::default()));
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
