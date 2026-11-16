//! Dirty cache-line ranges of one mapped backing, shared by every mapping of
//! that backing (see `NativeExclusion`).
//!
//! Durable flushes used to write back whole chunks or log blocks: at least
//! 512 KiB per call, about 240 µs of CLWB on Optane even when the lines are
//! clean. A flush now writes back only the lines stored to since the last
//! flush that covered them. Writing back a clean line has no durability
//! effect, so this is exact provided every store into the mapping is recorded
//! here after it completes. The mutating primitives of `FileBackedMapping`
//! (`write_bytes`, `store_atomic_word` and the forward-cell atomics) do that.
//! The persistence simulator samples only these ranges, so its crash tests
//! fail if a store is ever left unrecorded.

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
/// modulo `SHARDS` picks its shard; ranges are split at piece boundaries.
#[derive(Debug)]
pub(crate) struct ShardedDirtyLines {
    shards: Box<[Shard]>,
    fine_limit: core::sync::atomic::AtomicUsize,
}

#[derive(Debug, Default)]
#[repr(align(128))]
struct Shard(std::sync::Mutex<DirtyLines>);

impl Default for ShardedDirtyLines {
    fn default() -> Self {
        Self {
            shards: (0..Self::SHARDS).map(|_| Shard::default()).collect(),
            fine_limit: core::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl ShardedDirtyLines {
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
            // Offset so coarse spans do not all start at shard 0.
            ((span + Self::SHARDS / 2) % Self::SHARDS, (span + 1) * Self::SPAN)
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
        for lines in &mut shards {
            all.extend(lines.drain());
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
