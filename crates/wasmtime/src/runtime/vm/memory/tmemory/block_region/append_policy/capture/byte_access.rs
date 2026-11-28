//! Byte-access exclusion of one actual backing, striped by address.
//!
//! The exclusion exists for the rebuildable forward cells
//! (`docs/shisoft/offset-forward-chain-model/mapping-lock`): a cell is
//! accessed with an 8-byte atomic, every other mapped access is a non-atomic
//! byte copy, and an atomic access must never overlap a non-atomic one. One
//! backing-wide `RwLock` taken in write mode by every copy gave that, but it
//! also serialized every mapped read and write of the backing, so commits of
//! different workers into their own chunks waited for each other (offset
//! builds, 8 workers: linear-memory commits ~320 us against ~50 us on the
//! object table).
//!
//! The backing is cut into `GRANULE`-byte granules, each mapped to a stripe
//! by a multiplicative hash (with `g % STRIPES` the first block of every
//! arena, where each worker starts its streams, shared one stripe). An
//! access takes the stripe of every granule its range touches (all stripes
//! once it touches `STRIPES` granules or more; a cell touches one), in one of
//! three classes:
//!
//! - `Write` (a copy into the mapping): alone on the stripe;
//! - `Read` (a copy out of, or a borrow of, the mapping): with other reads;
//! - `Cell` (an atomic cell access): with other cell accesses.
//!
//! Two accesses that overlap share a granule and so a stripe; they run at
//! once only if both read or both are atomic, and neither pair is a data
//! race. Disjoint ranges on different stripes never wait for each other. A
//! region's header and block table hold no forward cell, so the region
//! exempts them (`exempt_cell_free_prefix`): every commit reads and writes
//! them, and with exclusion there their stripe serialized the workers again
//! (8 workers: 458 of 472 us of byte-access waits per linear-memory commit on
//! one stripe). A cell access inside the exempt bytes is refused.
//!
//! Every acquirer takes its stripes in ascending index order and holds no
//! other stripe of this backing when it starts. A waiting writer stops new
//! reads and cell accesses on its stripe, and a waiting cell access stops new
//! reads, so a stream of reads cannot starve either; none of these waits
//! points to a lower stripe, so the stripes cannot deadlock among
//! themselves. A panic while holding an access poisons its stripes, as the
//! `RwLock` did. Model:
//! `docs/shisoft/offset-forward-chain-model/mapping-lock/StripedMappingCell.tla`.

use crate::prelude::*;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

/// Granule size: a page, so the small record, entry and metadata copies of a
/// commit touch one or two stripes.
const GRANULE_SHIFT: u32 = 12;
/// Stripe count. An access of `STRIPES` granules (256 KiB) or more takes
/// them all. Each stripe is one cache line, and a reader touches the lines of
/// the stripes it reads: 64 lines keep that footprint small for read-heavy
/// single-thread work (256 cost Zero offset reads 3-7 % in the A/B), and
/// hashed granules still spread the workers' streams over them.
const STRIPES: usize = 64;
/// Accesses touching at most this many stripes keep their stripe list inline.
const INLINE: usize = 4;

const POISONED: &str = "mapped backing byte-access lock poisoned";

/// The access classes; see the module documentation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Class {
    Write,
    Read,
    Cell,
}

/// One stripe's state in one word: holders and waiters of each class and the
/// poison flag. Uncontended accesses only compare-and-swap the word; a waiter
/// registers its count and sleeps on the condition variable under the mutex,
/// and a release that sees any waiter takes the mutex to wake them (the
/// waiter holds the mutex from its registration to its wait, so the wake
/// cannot fall between them).
mod word {
    pub(super) const READ_SHIFT: u32 = 0;
    pub(super) const CELL_SHIFT: u32 = 16;
    pub(super) const WRITER: u64 = 1 << 32;
    pub(super) const WAIT_WRITE_SHIFT: u32 = 33;
    pub(super) const WAIT_CELL_SHIFT: u32 = 43;
    pub(super) const WAIT_READ_SHIFT: u32 = 53;
    pub(super) const POISONED: u64 = 1 << 63;
    const HOLD_MASK: u64 = 0xffff;
    const WAIT_MASK: u64 = 0x3ff;
    pub(super) fn holders(word: u64, shift: u32) -> u64 {
        (word >> shift) & HOLD_MASK
    }
    pub(super) fn waiters(word: u64, shift: u32) -> u64 {
        (word >> shift) & WAIT_MASK
    }
    pub(super) fn any_waiter(word: u64) -> bool {
        waiters(word, WAIT_WRITE_SHIFT)
            | waiters(word, WAIT_CELL_SHIFT)
            | waiters(word, WAIT_READ_SHIFT)
            != 0
    }
    pub(super) const HOLD_MAX: u64 = HOLD_MASK;
    pub(super) const WAIT_MAX: u64 = WAIT_MASK;
}

impl Class {
    /// What one holder of this class adds to the word.
    #[inline]
    fn hold(self) -> u64 {
        match self {
            Class::Write => word::WRITER,
            Class::Read => 1 << word::READ_SHIFT,
            Class::Cell => 1 << word::CELL_SHIFT,
        }
    }
    /// What one waiter of this class adds to the word.
    #[inline]
    fn wait(self) -> u64 {
        1 << match self {
            Class::Write => word::WAIT_WRITE_SHIFT,
            Class::Read => word::WAIT_READ_SHIFT,
            Class::Cell => word::WAIT_CELL_SHIFT,
        }
    }
    /// Whether the word admits one more holder of this class: a write alone;
    /// a cell access with cells, unless a write waits; a read with reads,
    /// unless a write or a cell access waits.
    #[inline]
    fn admitted_by(self, state: u64) -> bool {
        use word::*;
        let writer = state & WRITER != 0;
        let readers = holders(state, READ_SHIFT);
        let cells = holders(state, CELL_SHIFT);
        let waiting_writes = waiters(state, WAIT_WRITE_SHIFT);
        let waiting_cells = waiters(state, WAIT_CELL_SHIFT);
        match self {
            Class::Write => !writer && readers == 0 && cells == 0,
            Class::Cell => !writer && readers == 0 && waiting_writes == 0 && cells < HOLD_MAX,
            Class::Read => {
                !writer
                    && cells == 0
                    && waiting_writes == 0
                    && waiting_cells == 0
                    && readers < HOLD_MAX
            }
        }
    }
    fn waiters_full(self, state: u64) -> bool {
        use word::*;
        let shift = match self {
            Class::Write => WAIT_WRITE_SHIFT,
            Class::Read => WAIT_READ_SHIFT,
            Class::Cell => WAIT_CELL_SHIFT,
        };
        waiters(state, shift) == WAIT_MAX
    }
}

/// One stripe per cache line, so workers on different stripes share no line.
#[derive(Debug)]
#[repr(align(64))]
struct Line<T>(T);

impl<T> core::ops::Deref for Line<T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

#[derive(Debug, Default)]
struct Stripe {
    state: AtomicU64,
    /// Held only to register a waiter, to wait and to wake.
    sleep: Mutex<()>,
    changed: Condvar,
}

impl Stripe {
    /// Become a holder if the current word admits `class`.
    #[inline]
    fn try_hold(&self, class: Class, mut state: u64, also_remove: u64) -> Result<(), u64> {
        loop {
            if state & word::POISONED != 0 || !class.admitted_by(state) {
                return Err(state);
            }
            match self.state.compare_exchange_weak(
                state,
                state + class.hold() - also_remove,
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(()),
                Err(current) => state = current,
            }
        }
    }

    #[inline]
    fn acquire(&self, class: Class) -> Result<()> {
        match self.try_hold(class, self.state.load(Ordering::Relaxed), 0) {
            Ok(()) => Ok(()),
            Err(state) => self.acquire_waiting(class, state),
        }
    }

    #[cold]
    #[inline(never)]
    fn acquire_waiting(&self, class: Class, state: u64) -> Result<()> {
        ensure!(state & word::POISONED == 0, "{POISONED}");
        // The state mutex guards no data; poisoning by a panicking holder is
        // the word's flag.
        let mut sleeping = self.sleep.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = self.state.load(Ordering::Relaxed);
        loop {
            ensure!(
                !class.waiters_full(state),
                "too many waiters on a byte-access stripe"
            );
            match self.state.compare_exchange_weak(
                state,
                state + class.wait(),
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(current) => state = current,
            }
        }
        loop {
            let state = self.state.load(Ordering::Acquire);
            if state & word::POISONED != 0 {
                self.state.fetch_sub(class.wait(), Ordering::AcqRel);
                // Others may have waited behind this one's count.
                self.changed.notify_all();
                bail!("{POISONED}");
            }
            if self.try_hold(class, state, class.wait()).is_ok() {
                return Ok(());
            }
            sleeping = self
                .changed
                .wait(sleeping)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    #[inline]
    fn release(&self, class: Class) {
        let state = self.state.fetch_sub(class.hold(), Ordering::AcqRel) - class.hold();
        if word::any_waiter(state) || std::thread::panicking() {
            self.release_waking();
        }
    }

    #[cold]
    #[inline(never)]
    fn release_waking(&self) {
        // A holder dropped while panicking poisons the stripe for later
        // accessors, as a poisoned `RwLock` did.
        if std::thread::panicking() {
            self.state.fetch_or(word::POISONED, Ordering::AcqRel);
        }
        // Waiters recheck their own admission.
        let _sleeping = self.sleep.lock().unwrap_or_else(|e| e.into_inner());
        self.changed.notify_all();
    }

    #[cfg(test)]
    fn would_block(&self, class: Class) -> bool {
        let state = self.state.load(Ordering::Acquire);
        state & word::POISONED != 0 || !class.admitted_by(state)
    }
}

#[derive(Debug)]
pub(in super::super::super) struct ByteAccessStripes {
    stripes: Box<[Line<Stripe>]>,
    /// Bytes `[0, cell_free)` hold no forward cell (the region header and
    /// block table, `exempt_cell_free_prefix`): reads and writes there take
    /// no stripe, as in object-table builds.
    cell_free: AtomicUsize,
}

impl Default for ByteAccessStripes {
    fn default() -> Self {
        Self {
            stripes: (0..STRIPES).map(|_| Line(Stripe::default())).collect(),
            cell_free: AtomicUsize::new(0),
        }
    }
}

/// A set of stripes, iterated in ascending order.
#[derive(Clone, Copy)]
struct StripeSet([u64; STRIPES / 64]);

impl StripeSet {
    fn len(&self) -> usize {
        self.0.iter().map(|word| word.count_ones() as usize).sum()
    }
    fn iter(self) -> impl Iterator<Item = usize> {
        self.0.into_iter().enumerate().flat_map(|(at, mut bits)| {
            core::iter::from_fn(move || {
                (bits != 0).then(|| {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    at * 64 + bit
                })
            })
        })
    }
}

/// The stripes an access holds, released when dropped.
enum Held {
    /// An exempt access.
    Nothing,
    /// An access within one granule (most of them).
    One(usize),
    Narrow([Option<usize>; INLINE]),
    Broad(Vec<usize>),
}

/// Holds the stripes of one access until dropped.
#[must_use]
pub(in super::super::super) struct ByteAccessGuard<'a> {
    stripes: &'a ByteAccessStripes,
    class: Class,
    held: Held,
}

impl Drop for ByteAccessGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        let release = |index: usize| self.stripes.stripes[index].release(self.class);
        match &self.held {
            Held::Nothing => {}
            Held::One(index) => release(*index),
            Held::Narrow(held) => held.iter().flatten().copied().for_each(release),
            Held::Broad(held) => held.iter().copied().for_each(release),
        }
    }
}

impl ByteAccessStripes {
    /// The stripe of granule `granule`: a multiplicative hash, so granules
    /// at aligned strides (the first block of every arena, which each worker
    /// starts its streams in) spread over the stripes instead of sharing one.
    #[inline]
    fn stripe_of_granule(granule: usize) -> usize {
        ((granule as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - STRIPES.trailing_zeros()))
            as usize
    }

    /// The stripes of the granules `[offset, offset + len)` touches, each
    /// once. An empty range names the stripe of `offset`; a range of
    /// `STRIPES` granules or more takes every stripe.
    fn stripes_of(offset: usize, len: usize) -> StripeSet {
        let first = offset >> GRANULE_SHIFT;
        let last = offset.saturating_add(len.max(1) - 1) >> GRANULE_SHIFT;
        if last - first + 1 >= STRIPES {
            return StripeSet([u64::MAX; STRIPES / 64]);
        }
        let mut set = StripeSet([0; STRIPES / 64]);
        for granule in first..=last {
            let index = Self::stripe_of_granule(granule);
            set.0[index / 64] |= 1 << (index % 64);
        }
        set
    }

    /// Exempt `[0, end)` from byte-access exclusion: the caller knows no
    /// forward cell lies there (a region's header and block table,
    /// `reserved_metadata_blocks`). Only grows. An access that took stripes
    /// before still releases them; one that skips them overlaps no cell
    /// access, since a cell inside the exempt bytes is refused.
    pub(in super::super::super) fn exempt_cell_free_prefix(&self, end: usize) {
        self.cell_free.fetch_max(end, Ordering::AcqRel);
    }

    #[inline]
    fn acquire(&self, offset: usize, len: usize, class: Class) -> Result<ByteAccessGuard<'_>> {
        let cell_free = self.cell_free.load(Ordering::Acquire);
        let exempt = offset.checked_add(len).is_some_and(|end| end <= cell_free);
        let mut guard = ByteAccessGuard {
            stripes: self,
            class,
            held: Held::Nothing,
        };
        if exempt {
            ensure!(
                class != Class::Cell,
                "rebuildable forward cell at {offset} lies in the cell-free region metadata"
            );
            return Ok(guard);
        }
        let take = |index: usize| {
            // Test builds with `WASMTIME_TX_PROFILE_WAITS=1`: waits per stripe.
            let _timed = super::super::super::wait_timer::Timed::new(
                super::super::super::wait_timer::indexed("w_stripe", index),
            );
            self.stripes[index].acquire(class)
        };
        // Most accesses (records, entries, cells) lie in one granule.
        let first = offset >> GRANULE_SHIFT;
        if offset.saturating_add(len.max(1) - 1) >> GRANULE_SHIFT == first {
            let index = Self::stripe_of_granule(first);
            take(index)?;
            guard.held = Held::One(index);
            return Ok(guard);
        }
        self.acquire_spanning(offset, len, guard)
    }

    #[inline(never)]
    fn acquire_spanning<'a>(
        &'a self,
        offset: usize,
        len: usize,
        mut guard: ByteAccessGuard<'a>,
    ) -> Result<ByteAccessGuard<'a>> {
        let class = guard.class;
        let take = |index: usize| {
            let _timed = super::super::super::wait_timer::Timed::new(
                super::super::super::wait_timer::indexed("w_stripe", index),
            );
            self.stripes[index].acquire(class)
        };
        let set = Self::stripes_of(offset, len);
        let count = set.len();
        // Stripes taken so far are released by the guard's drop if a later
        // one fails.
        guard.held = if count > INLINE {
            Held::Broad(Vec::with_capacity(count))
        } else {
            Held::Narrow([None; INLINE])
        };
        for (slot, index) in set.iter().enumerate() {
            take(index)?;
            match &mut guard.held {
                Held::Narrow(held) => held[slot] = Some(index),
                Held::Broad(held) => held.push(index),
                Held::Nothing | Held::One(_) => unreachable!(),
            }
        }
        Ok(guard)
    }

    /// Exclusive access to `[offset, offset + len)` for a non-atomic copy
    /// into the mapping.
    #[inline]
    pub(in super::super::super) fn exclusive(
        &self,
        offset: usize,
        len: usize,
    ) -> Result<ByteAccessGuard<'_>> {
        self.acquire(offset, len, Class::Write)
    }

    /// Access to `[offset, offset + len)` for a non-atomic copy out of, or a
    /// borrow of, the mapping: shared with other reads, never with a write
    /// or a cell access.
    #[inline]
    pub(in super::super::super) fn read(
        &self,
        offset: usize,
        len: usize,
    ) -> Result<ByteAccessGuard<'_>> {
        self.acquire(offset, len, Class::Read)
    }

    /// Shared access to the 8-byte cell at `offset`, for atomic accessors:
    /// they may overlap each other, never a copy. An aligned cell lies in one
    /// granule. The accessor rejects an unaligned offset after taking this
    /// guard and before any access, so its stripe need not cover the bytes.
    #[inline]
    pub(in super::super::super) fn shared_cell(
        &self,
        offset: usize,
    ) -> Result<ByteAccessGuard<'_>> {
        self.acquire(offset - offset % 8, 8, Class::Cell)
    }

    /// Exclusive access to the whole backing.
    pub(in super::super::super) fn exclusive_all(&self) -> Result<ByteAccessGuard<'_>> {
        self.exclusive(0, usize::MAX)
    }

    /// Poison every stripe, as a panic during a broad copy would.
    #[cfg(test)]
    pub(in super::super::super) fn poison_for_test(&self) {
        std::thread::scope(|scope| {
            let _ = scope
                .spawn(|| {
                    let _guard = self.exclusive_all().unwrap();
                    panic!("poison mapped byte access");
                })
                .join();
        });
    }

    #[cfg(test)]
    fn would_block(&self, offset: usize, len: usize, class: Class) -> bool {
        Self::stripes_of(offset, len)
            .iter()
            .any(|index| self.stripes[index].would_block(class))
    }

    /// Whether a copy into `[offset, offset + len)` would wait now.
    #[cfg(test)]
    pub(in super::super::super) fn copy_would_block(&self, offset: usize, len: usize) -> bool {
        self.would_block(offset, len, Class::Write)
    }

    /// Whether a read of `[offset, offset + len)` would wait now.
    #[cfg(test)]
    pub(in super::super::super) fn read_would_block(&self, offset: usize, len: usize) -> bool {
        self.would_block(offset, len, Class::Read)
    }

    /// Whether an atomic access of the cell at `offset` would wait now.
    #[cfg(test)]
    pub(in super::super::super) fn cell_would_block(&self, offset: usize) -> bool {
        self.would_block(offset - offset % 8, 8, Class::Cell)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: usize = 1 << GRANULE_SHIFT;

    /// The first granule at or after `from` whose stripe differs from those
    /// of every granule in `taken`.
    fn granule_apart(from: usize, taken: &[usize]) -> usize {
        let used: Vec<usize> = taken
            .iter()
            .map(|&g| ByteAccessStripes::stripe_of_granule(g))
            .collect();
        (from..)
            .find(|&g| !used.contains(&ByteAccessStripes::stripe_of_granule(g)))
            .unwrap()
    }

    #[test]
    fn overlapping_copies_exclude_and_disjoint_copies_do_not() -> Result<()> {
        let stripes = ByteAccessStripes::default();
        let held = stripes.exclusive(PAGE + 100, 64)?;
        // Same granule, and a range that straddles into it.
        assert!(stripes.copy_would_block(PAGE + 4000, 8));
        assert!(stripes.copy_would_block(PAGE - 8, 16));
        // Granules on other stripes.
        let apart = granule_apart(0, &[1]);
        assert!(!stripes.copy_would_block(apart * PAGE, PAGE));
        assert!(!stripes.copy_would_block(granule_apart(64, &[1]) * PAGE, 64));
        // A broad scan waits for any copy.
        assert!(stripes.copy_would_block(0, STRIPES * PAGE));
        drop(held);
        assert!(!stripes.copy_would_block(0, STRIPES * PAGE));
        Ok(())
    }

    #[test]
    fn aligned_granules_spread_over_the_stripes() {
        // The first granule of every 64-block arena, as each worker's streams
        // start there: modulo striping put them all on one stripe.
        let stripes: std::collections::BTreeSet<usize> = (0..64)
            .map(|arena| ByteAccessStripes::stripe_of_granule(arena * 64))
            .collect();
        assert!(stripes.len() >= 48, "{} stripes", stripes.len());
        assert!((0..100_000).all(|g| ByteAccessStripes::stripe_of_granule(g) < STRIPES));
    }

    #[test]
    fn a_cell_excludes_copies_of_its_bytes_only() -> Result<()> {
        let stripes = ByteAccessStripes::default();
        let cell = stripes.shared_cell(3 * PAGE + 64)?;
        // Another atomic accessor of the same stripe is admitted.
        drop(stripes.shared_cell(3 * PAGE + 64)?);
        assert!(stripes.copy_would_block(3 * PAGE, 128));
        assert!(stripes.copy_would_block(0, 16 * PAGE));
        assert!(!stripes.copy_would_block(granule_apart(0, &[3]) * PAGE, 128));
        drop(cell);
        assert!(!stripes.copy_would_block(3 * PAGE, 128));
        Ok(())
    }

    #[test]
    fn broad_and_aliased_runs_take_each_stripe_once() -> Result<()> {
        let stripes = ByteAccessStripes::default();
        // A copy over two granules holds both their stripes.
        let held = stripes.exclusive((STRIPES - 1) * PAGE + 10, PAGE)?;
        assert!(stripes.copy_would_block(STRIPES * PAGE, 8));
        assert!(stripes.copy_would_block((STRIPES - 1) * PAGE, 8));
        drop(held);
        // Ranges of many granules alias stripes; each is taken once.
        drop(stripes.exclusive(PAGE, STRIPES * PAGE + 1)?);
        drop(stripes.exclusive(PAGE, (STRIPES - 1) * PAGE)?);
        drop(stripes.read(PAGE, 100 * PAGE)?);
        // An empty copy still names its stripe; a copy at the very top of the
        // address space does not overflow.
        drop(stripes.exclusive(5 * PAGE, 0)?);
        drop(stripes.exclusive(usize::MAX - 3, 8)?);
        for index in 0..STRIPES {
            assert!(!stripes.stripes[index].would_block(Class::Write));
        }
        Ok(())
    }

    #[test]
    fn disjoint_copies_hold_their_stripes_at_once() -> Result<()> {
        use std::sync::Barrier;
        let stripes = ByteAccessStripes::default();
        let granules = [0, granule_apart(1, &[0])];
        // Both threads hold their stripe at the barrier: only possible if the
        // two copies do not exclude each other.
        let barrier = Barrier::new(2);
        std::thread::scope(|scope| {
            for granule in granules {
                let (stripes, barrier) = (&stripes, &barrier);
                scope.spawn(move || {
                    let _guard = stripes.exclusive(granule * PAGE, 256).unwrap();
                    barrier.wait();
                });
            }
        });
        Ok(())
    }

    #[test]
    fn reads_share_and_exclude_writes_and_cells() -> Result<()> {
        let stripes = ByteAccessStripes::default();
        let apart = granule_apart(1, &[0]);
        let read = stripes.read(0, 48)?;
        // Another read of the same bytes, and a broad read, are admitted.
        drop(stripes.read(16, 64)?);
        drop(stripes.read(0, STRIPES * PAGE)?);
        assert!(stripes.copy_would_block(0, 8));
        assert!(stripes.cell_would_block(64));
        assert!(!stripes.cell_would_block(apart * PAGE + 64));
        drop(read);
        let cell = stripes.shared_cell(64)?;
        assert!(stripes.read_would_block(0, 48));
        assert!(!stripes.read_would_block(apart * PAGE, 48));
        drop(cell);
        let write = stripes.exclusive(0, 8)?;
        assert!(stripes.read_would_block(0, 48));
        drop(write);
        assert!(!stripes.read_would_block(0, 48));
        Ok(())
    }

    #[test]
    fn a_waiting_write_or_cell_stops_new_reads() -> Result<()> {
        use std::sync::mpsc;
        let stripes = ByteAccessStripes::default();
        for class in [Class::Write, Class::Cell] {
            let read = stripes.read(0, 48)?;
            let (done_tx, done_rx) = mpsc::channel();
            std::thread::scope(|scope| -> Result<()> {
                let stripes = &stripes;
                scope.spawn(move || {
                    let guard = stripes.acquire(64, 8, class).unwrap();
                    done_tx.send(()).unwrap();
                    drop(guard);
                });
                // The other access waits behind the read; once it is
                // counted as waiting, a new read of its stripe waits too.
                let deadline = std::time::Instant::now()
                    + crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT;
                while !stripes.read_would_block(0, 48) {
                    ensure!(
                        std::time::Instant::now() < deadline,
                        "{class:?} never waited"
                    );
                    std::thread::yield_now();
                }
                assert!(done_rx.try_recv().is_err());
                drop(read);
                done_rx.recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)?;
                Ok(())
            })?;
            assert!(!stripes.read_would_block(0, 48));
        }
        Ok(())
    }

    #[test]
    fn the_cell_free_prefix_takes_no_stripe_and_refuses_cells() -> Result<()> {
        let stripes = ByteAccessStripes::default();
        stripes.exempt_cell_free_prefix(2 * PAGE);
        stripes.exempt_cell_free_prefix(PAGE);
        let write = stripes.exclusive(0, 2 * PAGE)?;
        // Nothing inside the prefix is held, so nothing waits for it.
        assert!(!stripes.read_would_block(0, 48));
        assert!(!stripes.copy_would_block(PAGE, 8));
        drop(stripes.read(0, 48)?);
        drop(write);
        // A range that leaves the prefix takes stripes as before.
        let read = stripes.read(2 * PAGE - 8, 16)?;
        assert!(stripes.copy_would_block(2 * PAGE, 8));
        drop(read);
        let error = stripes.shared_cell(64).err().unwrap();
        assert!(error.to_string().contains("cell-free"), "{error}");
        drop(stripes.shared_cell(2 * PAGE + 64)?);
        Ok(())
    }

    #[test]
    fn mixed_classes_exclude_under_contention() {
        use core::sync::atomic::AtomicU32;
        // Four granules; every access covers one or two of them. Per granule
        // and class, how many accesses are inside now.
        const GRANULES: usize = 4;
        let stripes = ByteAccessStripes::default();
        let inside: Vec<[AtomicU32; 3]> = (0..GRANULES).map(|_| Default::default()).collect();
        std::thread::scope(|scope| {
            for worker in 0..8u64 {
                let (stripes, inside) = (&stripes, &inside);
                scope.spawn(move || {
                    let mut seed = worker.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
                    for _ in 0..3000 {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        let class = [Class::Write, Class::Read, Class::Cell][(seed % 3) as usize];
                        let first = ((seed >> 8) % GRANULES as u64) as usize;
                        let last = if class == Class::Cell {
                            first
                        } else {
                            (first + ((seed >> 16) % 2) as usize).min(GRANULES - 1)
                        };
                        let len = (last - first + 1) * PAGE - 64;
                        let guard = stripes.acquire(first * PAGE + 32, len, class).unwrap();
                        let me = class as usize;
                        for granule in first..=last {
                            inside[granule][me].fetch_add(1, Ordering::SeqCst);
                        }
                        for granule in first..=last {
                            let [w, r, c] = &inside[granule];
                            let (w, r, c) = (
                                w.load(Ordering::SeqCst),
                                r.load(Ordering::SeqCst),
                                c.load(Ordering::SeqCst),
                            );
                            match class {
                                Class::Write => assert!(w == 1 && r == 0 && c == 0),
                                Class::Read => assert!(w == 0 && c == 0),
                                Class::Cell => assert!(w == 0 && r == 0),
                            }
                        }
                        for granule in first..=last {
                            inside[granule][me].fetch_sub(1, Ordering::SeqCst);
                        }
                        drop(guard);
                    }
                });
            }
        });
        for index in 0..STRIPES {
            assert_eq!(stripes.stripes[index].state.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn poison_is_reported_on_every_path() {
        let stripes = ByteAccessStripes::default();
        stripes.poison_for_test();
        for result in [
            stripes.exclusive(0, 8).map(drop),
            stripes.read(0, 8).map(drop),
            stripes.shared_cell(64).map(drop),
            stripes.exclusive_all().map(drop),
        ] {
            assert!(result.unwrap_err().to_string().contains(POISONED));
        }
    }
}
