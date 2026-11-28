//! Dirty cache-line ranges of one mapped backing, shared by every mapping of
//! that backing (see `NativeExclusion`).
//!
//! Durable flushes used to write back whole chunks or log blocks: at least
//! 512 KiB per call, about 240 µs of CLWB on Optane even when the lines are
//! clean. A flush now writes back only the lines stored to since the last
//! flush that covered them. Writing back a clean line has no durability
//! effect, so this is exact provided every store that must become durable is
//! recorded here after it completes. The mutating primitives of
//! `FileBackedMapping` (`write_bytes`, `store_atomic_word`) do that. The
//! persistence simulator samples only these ranges, so its crash tests fail
//! if such a store is ever left unrecorded.
//!
//! # Keeping the set bounded
//!
//! A recorded line stays until a flush covers it, so every recorded store
//! must be covered by some later flush. Two kinds of store land in a block
//! no later flush of its stream covers, and are handled where they are
//! written:
//!
//! - A stream link (`next_block` of a log block, `next_chunk` of a data
//!   chunk), stored into the previous tail when a stream rolls over: the
//!   native regions flush that header line at once (`append_log_entry`,
//!   `append_data_record`). The link is a hint that needs no durability
//!   (recovery orders a stream by sequence numbers), and the next fence
//!   orders it.
//! - A rebuildable forward cell (persistent offsets): counted as a store,
//!   never marked (`FileBackedMapping::record_rebuildable_store`). Every
//!   open rebuilds the cells from the durable chains, so a cell needs no
//!   write-back.
//!
//! Test: `dirty_bound_tests.rs`.
//!
//! # Whose write-back a clean line may rely on
//!
//! The set is shared by every thread storing into the backing, and a DAX
//! write-back is two steps on one thread: CLWB, then SFENCE, which orders only
//! the issuing thread's CLWBs. A flush that takes a dirty line therefore owes
//! that line a CLWB and a fence, and until its thread has fenced, the line is
//! not durable although it is no longer dirty. Such a line is *in flight*.
//! `take_for_write_back` (the DAX flushes) keeps every line it takes in
//! flight, tagged with the taking thread's `FenceClock`, and also returns the
//! lines of its range that another thread holds in flight. The caller writes
//! those back itself, so its own fence covers every line of its range: a
//! flush never relies on a write-back that another thread has not yet fenced.
//! A thread's fence (`thread_fenced`, called by `PersistEngine::fence`)
//! advances its clock; entries taken before it are then durable and are
//! dropped the next time their shard is searched. The plain `take` (the
//! file-backed flush, whose `msync` covers its whole range whatever the
//! marks say) neither records nor consults in-flight lines.

use crate::prelude::*;
use smallvec::SmallVec;
use std::ops::Range;

/// Granularity of tracking and of hardware write-back.
pub(crate) const LINE: usize = 64;

/// Ranges one `take` returns; a flush rarely finds more than a few.
pub(crate) type TakenLines = SmallVec<[Range<usize>; 4]>;

/// Disjoint, non-adjacent line-aligned ranges, sorted by start. A shard holds
/// few at a time, and the vector keeps its capacity, so marking and taking
/// allocate nothing in steady state (a map would free and reallocate a node
/// whenever it emptied, often on another thread).
#[derive(Debug, Default)]
pub(crate) struct DirtyLines {
    ranges: Vec<(usize, usize)>,
    /// Lines taken for a DAX write-back whose thread has not fenced since
    /// (module docs). Unsorted and few: fenced entries are dropped by the
    /// next `take_for_write_back` on this set.
    in_flight: Vec<InFlight>,
}

/// One thread's count of completed fences. A line taken when the count was
/// `n` is durable once the count exceeds `n`: the taker's CLWB ran before its
/// flush returned, and that fence came after it.
///
/// Aligned to 128 bytes so the count, which its thread increments at every
/// fence, shares no cache line (nor the adjacent-line prefetch pair) with
/// the `Arc` reference counts, which other threads change when they drop an
/// in-flight entry, or with whatever the allocator puts next to it.
/// `ArcInner` is `repr(C)` with the two counts first, so the data starts 128
/// bytes after them.
#[derive(Debug, Default)]
#[repr(align(128))]
pub(crate) struct FenceClock(core::sync::atomic::AtomicU64);

const _: () = assert!(core::mem::align_of::<FenceClock>() == 128);

std::thread_local! {
    static THREAD_FENCES: std::sync::Arc<FenceClock> = Default::default();
}

/// This thread completed a fence that orders its earlier write-backs (DAX
/// SFENCE): every line it holds in flight is durable from here on. Call after
/// the fence instruction, never before.
pub(crate) fn thread_fenced() {
    use core::sync::atomic::Ordering;
    // Only this thread stores to its clock. During thread teardown the clock
    // may be gone; its entries then stay in flight, which is the safe side.
    let _ = THREAD_FENCES.try_with(|clock| clock.0.fetch_add(1, Ordering::AcqRel));
}

/// The calling thread's clock, or a clock that never advances when the
/// thread is being torn down (its takes then stay in flight).
fn thread_clock() -> std::sync::Arc<FenceClock> {
    THREAD_FENCES
        .try_with(std::sync::Arc::clone)
        .unwrap_or_default()
}

/// Lines `start..end`, taken by the thread of `taker` when it had completed
/// `fences` fences.
#[derive(Debug)]
struct InFlight {
    start: usize,
    end: usize,
    taker: std::sync::Arc<FenceClock>,
    fences: u64,
}

/// What the in-flight scans of `take_for_write_back` did, for the
/// wait-timer profile: counted per thread in test builds with the profile
/// on, and recorded by `record` after the shard locks are released. In other
/// builds every function here is empty, so the take loop has no counting
/// code and its closures capture nothing for it.
mod scan_counts {
    use super::{FenceClock, InFlight, TakenLines};
    use std::sync::Arc;

    #[cfg(test)]
    #[derive(Default)]
    struct Counts {
        /// In-flight entries found in the searched shards.
        entries: u64,
        /// Entries of other threads whose fence clock was loaded (all of
        /// them: the scan reads every entry's clock).
        foreign_loaded: u64,
        /// Entries of other threads dropped (their taker had fenced).
        foreign_dropped: u64,
        /// Ranges written back for another thread's unfenced take.
        foreign: alloc::vec::Vec<core::ops::Range<usize>>,
    }

    #[cfg(test)]
    std::thread_local! {
        static COUNTS: core::cell::RefCell<Counts> = Default::default();
    }

    #[cfg(test)]
    fn foreign_entries(in_flight: &[InFlight], taker: &Arc<FenceClock>) -> u64 {
        in_flight.iter().filter(|entry| !Arc::ptr_eq(&entry.taker, taker)).count() as u64
    }

    /// `taker`'s take is about to scan `in_flight`.
    #[inline(always)]
    pub(super) fn before(_in_flight: &[InFlight], _taker: &Arc<FenceClock>) {
        #[cfg(test)]
        if super::super::wait_timer::counting() {
            let foreign = foreign_entries(_in_flight, _taker);
            COUNTS.with(|counts| {
                let mut counts = counts.borrow_mut();
                counts.entries += _in_flight.len() as u64;
                counts.foreign_loaded += foreign;
                counts.foreign_dropped += foreign;
            });
        }
    }

    /// The scan kept `in_flight` (before this take's own entries are added)
    /// and found `foreign` to write back.
    #[inline(always)]
    pub(super) fn after(_in_flight: &[InFlight], _taker: &Arc<FenceClock>, _foreign: &TakenLines) {
        #[cfg(test)]
        if super::super::wait_timer::counting() {
            let kept = foreign_entries(_in_flight, _taker);
            COUNTS.with(|counts| {
                let mut counts = counts.borrow_mut();
                counts.foreign_dropped = counts.foreign_dropped.saturating_sub(kept);
                counts.foreign.extend(_foreign.iter().cloned());
            });
        }
    }

    /// Record and reset this thread's counts of one `take_for_write_back`
    /// of `offset..`.
    #[inline(always)]
    pub(super) fn record(_offset: usize) {
        #[cfg(test)]
        if super::super::wait_timer::counting() {
            use super::super::wait_timer::{count, indexed};
            use super::LINE;
            let counts = COUNTS.with(|counts| core::mem::take(&mut *counts.borrow_mut()));
            let ranges = counts.foreign.len() as u64;
            let lines = counts.foreign.iter().map(|range| range.len() / LINE).sum::<usize>();
            count("n_inflight_entries", counts.entries);
            count("n_inflight_foreign_loaded", counts.foreign_loaded);
            count("n_inflight_foreign_dropped", counts.foreign_dropped);
            count("n_inflight_foreign_ranges", ranges);
            count("n_inflight_foreign_lines", lines as u64);
            // Takes per block of the request, and foreign write-backs there.
            count(indexed("n_take_block", _offset / super::super::BLOCK_SIZE), ranges);
            // Which lines other threads' unfenced takes made this one write
            // back.
            for range in &counts.foreign {
                let lines = (range.len() / LINE) as u64;
                count(indexed("n_foreign_wb_at_line", range.start / LINE), lines);
            }
        }
    }
}

fn line_range(offset: usize, len: usize) -> Option<Range<usize>> {
    if len == 0 {
        return None;
    }
    let start = offset / LINE * LINE;
    let end = offset.checked_add(len)?.checked_next_multiple_of(LINE)?;
    Some(start..end)
}

impl DirtyLines {
    /// Record bytes `offset..offset + len` as stored but not yet written back.
    pub(crate) fn mark(&mut self, offset: usize, len: usize) {
        let Some(Range { start, end }) = line_range(offset, len) else {
            return;
        };
        // Ranges `first..last` overlap or touch `start..end`; ends are sorted
        // too, since the ranges are disjoint.
        let first = self.ranges.partition_point(|&(_, e)| e < start);
        let last = self.ranges.partition_point(|&(s, _)| s <= end);
        if first == last {
            self.ranges.insert(first, (start, end));
            return;
        }
        let merged = (
            start.min(self.ranges[first].0),
            end.max(self.ranges[last - 1].1),
        );
        self.ranges[first] = merged;
        self.ranges.drain(first + 1..last);
    }

    /// Remove the dirty parts of `offset..offset + len`, widened to whole
    /// lines, passing each to `taken` in address order. Parts of a dirty range
    /// outside the request stay dirty.
    pub(crate) fn take_each(
        &mut self,
        offset: usize,
        len: usize,
        mut taken: impl FnMut(Range<usize>),
    ) {
        let Some(request) = line_range(offset, len) else {
            return;
        };
        let first = self.ranges.partition_point(|&(_, e)| e <= request.start);
        let last = self.ranges.partition_point(|&(s, _)| s < request.end);
        if first == last {
            return;
        }
        for &(start, end) in &self.ranges[first..last] {
            taken(start.max(request.start)..end.min(request.end));
        }
        let (left, right) = (self.ranges[first].0, self.ranges[last - 1].1);
        let keep_left = (left < request.start).then_some((left, request.start));
        let keep_right = (right > request.end).then_some((request.end, right));
        self.ranges
            .splice(first..last, keep_left.into_iter().chain(keep_right));
    }

    /// The lines of `offset..offset + len` the calling flush must write back
    /// itself, passed to `write_back`: the dirty ones, which are removed
    /// (`take_each`) and kept in flight for `taker`, then the ones another
    /// thread took and has not fenced since. The two groups may overlap.
    /// Entries whose taker has fenced are dropped on the way.
    fn take_for_write_back(
        &mut self,
        offset: usize,
        len: usize,
        taker: &std::sync::Arc<FenceClock>,
        mut write_back: impl FnMut(Range<usize>),
    ) {
        use core::sync::atomic::Ordering;
        let Some(request) = line_range(offset, len) else {
            return;
        };
        let fences = taker.0.load(Ordering::Acquire);
        let mut taken = TakenLines::new();
        self.take_each(offset, len, |range| taken.push(range));
        let mut foreign = TakenLines::new();
        scan_counts::before(&self.in_flight, taker);
        self.in_flight.retain(|entry| {
            if entry.taker.0.load(Ordering::Acquire) > entry.fences {
                return false;
            }
            if !std::sync::Arc::ptr_eq(&entry.taker, taker)
                && entry.start < request.end
                && request.start < entry.end
            {
                foreign.push(entry.start.max(request.start)..entry.end.min(request.end));
            }
            true
        });
        scan_counts::after(&self.in_flight, taker, &foreign);
        for range in taken {
            self.in_flight.push(InFlight {
                start: range.start,
                end: range.end,
                taker: taker.clone(),
                fences,
            });
            write_back(range);
        }
        foreign.into_iter().for_each(write_back);
    }

    /// `take_each`, collected.
    #[cfg(test)]
    pub(crate) fn take(&mut self, offset: usize, len: usize) -> Vec<Range<usize>> {
        let mut taken = Vec::new();
        self.take_each(offset, len, |range| taken.push(range));
        taken
    }

    /// Remove and return every dirty range.
    pub(crate) fn drain(&mut self) -> Vec<Range<usize>> {
        self.ranges.drain(..).map(|(start, end)| start..end).collect()
    }

    #[cfg(test)]
    pub(crate) fn ranges(&self) -> Vec<Range<usize>> {
        self.ranges.iter().map(|&(start, end)| start..end).collect()
    }
}

/// `DirtyLines` split by address into independently locked shards, so
/// handles storing into different arenas never share a lock or cache line.
/// The block-table area at the start of a file (below `fine_limit`, set by
/// the region) is cut into `FINE_SPAN` pieces, one arena's block-table
/// entries each; the rest into one piece per block. A piece's span index
/// picks its shard (`piece`: modulo `SHARDS`, blocks also turned per
/// arena); ranges are split at piece boundaries.
#[derive(Debug)]
pub(crate) struct ShardedDirtyLines {
    shards: Box<[Shard]>,
    fine_limit: core::sync::atomic::AtomicUsize,
}

#[derive(Debug, Default)]
#[repr(align(128))]
struct Shard(std::sync::Mutex<DirtyLines>);

const _: () = assert!(
    ShardedDirtyLines::SHARDS.is_power_of_two()
        && ShardedDirtyLines::SHARDS == super::arenas::DEFAULT_ARENA_BLOCKS
);

impl Default for ShardedDirtyLines {
    fn default() -> Self {
        Self {
            shards: (0..Self::SHARDS).map(|_| Shard::default()).collect(),
            fine_limit: core::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl ShardedDirtyLines {
    /// A power of two (`piece` reverses bits), equal to the default arena
    /// size in blocks.
    const SHARDS: usize = 64;
    /// 64 block-table entries of 32 bytes: one default arena.
    const FINE_SPAN: usize = 2 * 1024;
    const SPAN: usize = super::BLOCK_SIZE;

    /// The piece of `at..end` starting at `at`: (shard, piece end).
    fn piece(at: usize, end: usize, fine_limit: usize) -> (usize, usize) {
        let (shard, piece_end) = if at < fine_limit {
            let span = at / Self::FINE_SPAN;
            (span % Self::SHARDS, ((span + 1) * Self::FINE_SPAN).min(fine_limit))
        } else {
            let span = at / Self::SPAN;
            // Offset so coarse spans do not all start at shard 0, and turn
            // each run of `SHARDS` blocks (one default arena) by a rotation
            // of its own: without it, block `i` of every arena falls in the
            // same shard, and concurrent committers, each writing the first
            // blocks of the arena it claimed, all lock that one shard. The
            // rotation is the arena index with its bits reversed, so the
            // first `2^k` arenas are spread `SHARDS / 2^k` shards apart.
            // Arena 0 keeps the plain mapping.
            let arena = span / Self::SHARDS % Self::SHARDS;
            let turn = arena.reverse_bits() >> (usize::BITS - Self::SHARDS.trailing_zeros());
            ((span + turn + Self::SHARDS / 2) % Self::SHARDS, (span + 1) * Self::SPAN)
        };
        (shard, piece_end.min(end))
    }

    fn shard(&self, index: usize) -> Result<std::sync::MutexGuard<'_, DirtyLines>> {
        self.shards[index]
            .0
            .lock()
            .map_err(|_| crate::format_err!("dirty line set poisoned"))
    }

    /// Run `f` on each piece of `offset..offset + len` with its shard locked.
    /// A piece is cut by the limit read before locking and rechecked after,
    /// so a concurrent `set_fine_limit` (which holds every shard) is seen.
    fn for_each_piece(
        &self,
        offset: usize,
        len: usize,
        mut f: impl FnMut(&mut DirtyLines, usize, usize),
    ) -> Result<()> {
        use core::sync::atomic::Ordering;
        let end = offset.saturating_add(len);
        let mut at = offset;
        while at < end {
            let limit = self.fine_limit.load(Ordering::Acquire);
            let (shard, piece_end) = Self::piece(at, end, limit);
            let _timed = super::wait_timer::Timed::new(super::wait_timer::indexed(
                if at < limit { "w_dirty_fine" } else { "w_dirty_block" },
                shard,
            ));
            let mut lines = self.shard(shard)?;
            if self.fine_limit.load(Ordering::Acquire) != limit {
                continue;
            }
            f(&mut lines, at, piece_end - at);
            at = piece_end;
        }
        Ok(())
    }

    /// Set the end of the block-table area. Re-files every dirty range under
    /// the new cut, holding every shard, so none is looked for in a shard it
    /// is not in.
    pub(crate) fn set_fine_limit(&self, limit: usize) -> Result<()> {
        use core::sync::atomic::Ordering;
        if self.fine_limit.load(Ordering::Acquire) == limit {
            return Ok(());
        }
        let mut shards = (0..Self::SHARDS)
            .map(|index| self.shard(index))
            .collect::<Result<Vec<_>>>()?;
        if self.fine_limit.load(Ordering::Acquire) == limit {
            return Ok(());
        }
        let mut all = Vec::new();
        let mut in_flight = Vec::new();
        for lines in &mut shards {
            all.extend(lines.drain());
            in_flight.append(&mut lines.in_flight);
        }
        self.fine_limit.store(limit, Ordering::Release);
        for range in all {
            let mut at = range.start;
            while at < range.end {
                let (shard, piece_end) = Self::piece(at, range.end, limit);
                shards[shard].mark(at, piece_end - at);
                at = piece_end;
            }
        }
        // In-flight lines are looked up by piece too.
        for entry in in_flight {
            let mut at = entry.start;
            while at < entry.end {
                let (shard, piece_end) = Self::piece(at, entry.end, limit);
                shards[shard].in_flight.push(InFlight {
                    start: at,
                    end: piece_end,
                    taker: entry.taker.clone(),
                    fences: entry.fences,
                });
                at = piece_end;
            }
        }
        Ok(())
    }

    pub(crate) fn mark(&self, offset: usize, len: usize) -> Result<()> {
        self.for_each_piece(offset, len, |lines, offset, len| lines.mark(offset, len))
    }

    /// `DirtyLines::take_each`, collected, with pieces that meet at a piece
    /// boundary rejoined.
    pub(crate) fn take(&self, offset: usize, len: usize) -> Result<TakenLines> {
        let mut taken = TakenLines::new();
        self.for_each_piece(offset, len, |lines, offset, len| {
            lines.take_each(offset, len, |range| match taken.last_mut() {
                Some(last) if last.end == range.start => last.end = range.end,
                _ => taken.push(range),
            })
        })?;
        Ok(taken)
    }

    /// The lines of `offset..offset + len` the calling thread must write
    /// back itself before its fence makes the range durable: the dirty lines,
    /// removed and kept in flight until this thread's next `thread_fenced`,
    /// and the lines another thread holds in flight (module docs). Ranges
    /// that meet are joined; a line may be returned twice.
    pub(crate) fn take_for_write_back(&self, offset: usize, len: usize) -> Result<TakenLines> {
        let taker = thread_clock();
        let mut lines = TakenLines::new();
        self.for_each_piece(offset, len, |dirty, offset, len| {
            dirty.take_for_write_back(offset, len, &taker, |range| {
                match lines.last_mut() {
                    Some(last) if last.end == range.start => last.end = range.end,
                    _ => lines.push(range),
                }
            })
        })?;
        scan_counts::record(offset);
        Ok(lines)
    }

    #[cfg(test)]
    pub(crate) fn ranges(&self) -> Result<Vec<Range<usize>>> {
        let mut all = Vec::new();
        for shard in 0..Self::SHARDS {
            all.extend(self.shard(shard)?.ranges());
        }
        all.sort_by_key(|range| range.start);
        let mut merged: Vec<Range<usize>> = Vec::new();
        for range in all {
            match merged.last_mut() {
                Some(last) if last.end == range.start => last.end = range.end,
                _ => merged.push(range),
            }
        }
        Ok(merged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_merge_touching_and_overlapping_lines() {
        let mut dirty = DirtyLines::default();
        dirty.mark(10, 4);
        assert_eq!(dirty.ranges(), vec![0..64]);
        dirty.mark(64, 1);
        assert_eq!(dirty.ranges(), vec![0..128]);
        dirty.mark(300, 10);
        assert_eq!(dirty.ranges(), vec![0..128, 256..320]);
        dirty.mark(100, 200);
        assert_eq!(dirty.ranges(), vec![0..320]);
        dirty.mark(5, 0);
        assert_eq!(dirty.ranges(), vec![0..320]);
    }

    #[test]
    fn take_returns_only_the_requested_dirty_lines() {
        let mut dirty = DirtyLines::default();
        dirty.mark(0, 64);
        dirty.mark(256, 256);
        assert_eq!(dirty.take(1024, 4096), Vec::<Range<usize>>::new());
        assert_eq!(dirty.take(300, 100), vec![256..448]);
        assert_eq!(dirty.ranges(), vec![0..64, 448..512]);
        assert_eq!(dirty.take(0, 1 << 20), vec![0..64, 448..512]);
        assert!(dirty.ranges().is_empty());
    }

    #[test]
    fn take_splits_a_range_around_the_request() {
        let mut dirty = DirtyLines::default();
        dirty.mark(0, 1024);
        assert_eq!(dirty.take(128, 64), vec![128..192]);
        assert_eq!(dirty.ranges(), vec![0..128, 192..1024]);
    }

    #[test]
    fn sharded_take_rejoins_pieces_across_spans() -> Result<()> {
        let dirty = ShardedDirtyLines::default();
        let limit = 64 * ShardedDirtyLines::FINE_SPAN;
        dirty.mark(limit - 64, 128)?;
        // Re-cutting keeps every dirty line findable.
        dirty.set_fine_limit(limit)?;
        assert_eq!(dirty.take(limit - 128, 256)?.to_vec(), vec![limit - 64..limit + 64]);
        for (span, base) in [
            (ShardedDirtyLines::FINE_SPAN, 0),
            (ShardedDirtyLines::SPAN, 8 * ShardedDirtyLines::SPAN),
        ] {
            dirty.mark(base + span - 64, 128)?;
            dirty.mark(base + 5 * span + 64, 64)?;
            assert_eq!(dirty.ranges()?.len(), 2);
            assert_eq!(
                dirty.take(base, 2 * span)?.to_vec(),
                vec![base + span - 64..base + span + 64]
            );
            assert_eq!(dirty.ranges()?.len(), 1);
            assert_eq!(dirty.take(base, 6 * span)?.len(), 1);
        }
        dirty.mark(10, 4000)?;
        dirty.set_fine_limit(0)?;
        assert_eq!(dirty.take(0, 8192)?.to_vec(), vec![0..4032]);
        Ok(())
    }

    /// The first blocks of different arenas fall in different shards: the
    /// first eight blocks of each of 8 arenas, the first four of 16.
    #[test]
    fn arenas_first_blocks_spread_over_shards() {
        let shard = |block: usize| {
            ShardedDirtyLines::piece(block * ShardedDirtyLines::SPAN, usize::MAX, 0).0
        };
        let arena = |index: usize| index * ShardedDirtyLines::SHARDS;
        for (arenas, blocks) in [(8, 8), (16, 4)] {
            let mut shards = (0..arenas)
                .flat_map(|a| (0..blocks).map(move |b| shard(arena(a) + b)))
                .collect::<Vec<_>>();
            shards.sort_unstable();
            shards.dedup();
            assert_eq!(shards.len(), arenas * blocks);
        }
        // Arena 0 keeps the plain mapping; any run of `SHARDS` blocks uses
        // every shard once.
        assert_eq!(shard(0), ShardedDirtyLines::SHARDS / 2);
        for a in [0, 1, 5, 63, 64, 1000] {
            let mut shards = (0..ShardedDirtyLines::SHARDS)
                .map(|b| shard(arena(a) + b))
                .collect::<Vec<_>>();
            shards.sort_unstable();
            assert_eq!(shards, (0..ShardedDirtyLines::SHARDS).collect::<Vec<_>>());
        }
    }

    /// A line taken for write-back stays in flight for other threads until
    /// its taker fences, also across a re-cut of the shards.
    #[test]
    fn taken_lines_stay_in_flight_until_the_taker_fences() -> Result<()> {
        let dirty = ShardedDirtyLines::default();
        let span = ShardedDirtyLines::FINE_SPAN;
        dirty.mark(span - 64, 128)?;
        assert_eq!(
            dirty.take_for_write_back(0, 2 * span)?.to_vec(),
            vec![span - 64..span + 64]
        );
        // The taker itself owes nothing more.
        assert!(dirty.take_for_write_back(0, 2 * span)?.is_empty());
        std::thread::scope(|scope| {
            scope
                .spawn(|| -> Result<()> {
                    // Another thread must write the overlap back itself.
                    assert_eq!(
                        dirty.take_for_write_back(span, 64)?.to_vec(),
                        vec![span..span + 64]
                    );
                    dirty.set_fine_limit(64 * span)?;
                    assert_eq!(
                        dirty.take_for_write_back(0, 2 * span)?.to_vec(),
                        vec![span - 64..span + 64]
                    );
                    // Its own fence does not release the first thread's lines.
                    thread_fenced();
                    assert_eq!(
                        dirty.take_for_write_back(0, span)?.to_vec(),
                        vec![span - 64..span]
                    );
                    Ok(())
                })
                .join()
                .unwrap()
        })?;
        thread_fenced();
        std::thread::scope(|scope| {
            scope
                .spawn(|| -> Result<()> {
                    assert!(dirty.take_for_write_back(0, 2 * span)?.is_empty());
                    Ok(())
                })
                .join()
                .unwrap()
        })?;
        assert!(dirty.ranges()?.is_empty());
        Ok(())
    }

    /// `DirtyLines::take_for_write_back` by `clock`: the lines returned, as
    /// a sorted list of single lines.
    fn take_lines(
        dirty: &mut DirtyLines,
        clock: &std::sync::Arc<FenceClock>,
        offset: usize,
        len: usize,
    ) -> Vec<usize> {
        let mut lines = Vec::new();
        dirty.take_for_write_back(offset, len, clock, |range| {
            lines.extend(range.step_by(LINE).map(|at| at / LINE))
        });
        lines.sort_unstable();
        lines.dedup();
        lines
    }

    /// Random marks, takes and fences by four threads' clocks against a
    /// per-line model of the module rule: a take returns the dirty lines of
    /// its request and every line of it another clock took and has not
    /// fenced since.
    #[test]
    fn random_takes_return_exactly_the_unfenced_foreign_lines() {
        const LINES: usize = 64;
        const CLOCKS: usize = 4;
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % bound as u64) as usize
        };
        let clocks: Vec<std::sync::Arc<FenceClock>> =
            (0..CLOCKS).map(|_| Default::default()).collect();
        let mut fences = [0u64; CLOCKS];
        let mut dirty = DirtyLines::default();
        let mut dirty_model = [false; LINES];
        // Per clock and line: the latest count at which it took the line.
        let mut taken_at = [[None::<u64>; LINES]; CLOCKS];
        let mut foreign_lines = 0;
        for _ in 0..50_000 {
            let offset = next(LINES) * LINE;
            let len = (1 + next(6) * LINE).min(LINES * LINE - offset);
            let lines = offset / LINE..(offset + len).div_ceil(LINE);
            let clock = next(CLOCKS);
            match next(4) {
                0 => {
                    dirty.mark(offset, len);
                    lines.for_each(|line| dirty_model[line] = true);
                }
                1 => {
                    clocks[clock].0.fetch_add(1, core::sync::atomic::Ordering::AcqRel);
                    fences[clock] += 1;
                }
                _ => {
                    let unfenced_elsewhere = |line: usize| {
                        (0..CLOCKS).any(|other| {
                            other != clock
                                && taken_at[other][line].is_some_and(|at| at >= fences[other])
                        })
                    };
                    let expected = lines
                        .clone()
                        .filter(|&line| dirty_model[line] || unfenced_elsewhere(line))
                        .collect::<Vec<_>>();
                    foreign_lines += lines
                        .clone()
                        .filter(|&line| !dirty_model[line] && unfenced_elsewhere(line))
                        .count();
                    for line in lines {
                        if core::mem::take(&mut dirty_model[line]) {
                            taken_at[clock][line] = Some(fences[clock]);
                        }
                    }
                    assert_eq!(take_lines(&mut dirty, &clocks[clock], offset, len), expected);
                }
            }
        }
        // The other threads' unfenced lines were exercised.
        assert!(foreign_lines > 0);
    }

    /// The fence count starts its own 128-byte block, past the `Arc` counts.
    #[test]
    fn fence_clock_is_off_the_arc_count_lines() {
        let clock = thread_clock();
        assert_eq!(std::sync::Arc::as_ptr(&clock) as usize % 128, 0);
        assert_eq!(core::mem::size_of::<FenceClock>(), 128);
    }

    /// Random marks and takes against a per-line bitmap.
    #[test]
    fn random_marks_and_takes_match_a_line_bitmap() {
        const LINES: usize = 96;
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % bound as u64) as usize
        };
        let mut dirty = DirtyLines::default();
        let mut model = [false; LINES];
        for _ in 0..20_000 {
            let offset = next(LINES * LINE);
            let len = next(12 * LINE).min(LINES * LINE - offset);
            let lines = if len == 0 {
                0..0
            } else {
                offset / LINE..(offset + len).div_ceil(LINE)
            };
            if next(3) == 0 {
                let mut expected = Vec::new();
                for line in lines.clone() {
                    if core::mem::take(&mut model[line]) {
                        expected.push(line * LINE..(line + 1) * LINE);
                    }
                }
                let mut taken = dirty.take(offset, len);
                // The model is per line; join adjacent lines to compare.
                let mut joined: Vec<Range<usize>> = Vec::new();
                for range in expected {
                    match joined.last_mut() {
                        Some(last) if last.end == range.start => last.end = range.end,
                        _ => joined.push(range),
                    }
                }
                taken.retain(|range| !range.is_empty());
                assert_eq!(taken, joined);
            } else {
                dirty.mark(offset, len);
                for line in lines {
                    model[line] = true;
                }
            }
            // Ranges stay sorted, disjoint, non-adjacent and exact.
            let ranges = dirty.ranges();
            assert!(ranges.windows(2).all(|w| w[0].end < w[1].start));
            let mut held = [false; LINES];
            for range in &ranges {
                assert!(range.start < range.end && range.start % LINE == 0);
                for line in range.start / LINE..range.end / LINE {
                    held[line] = true;
                }
            }
            assert_eq!(held, model);
        }
    }

    #[test]
    fn take_of_nothing_is_empty() {
        let mut dirty = DirtyLines::default();
        dirty.mark(64, 64);
        assert!(dirty.take(64, 0).is_empty());
        assert_eq!(dirty.ranges(), vec![64..128]);
    }
}
