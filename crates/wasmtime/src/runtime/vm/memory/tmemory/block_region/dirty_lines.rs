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
use std::collections::BTreeMap;
use std::ops::Range;

/// Granularity of tracking and of hardware write-back.
pub(crate) const LINE: usize = 64;

/// Disjoint, non-adjacent line-aligned ranges keyed by start.
#[derive(Debug, Default)]
pub(crate) struct DirtyLines {
    ranges: BTreeMap<usize, usize>,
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
        let Some(Range { mut start, mut end }) = line_range(offset, len) else {
            return;
        };
        // Merge with every range that overlaps or touches `start..end`.
        if let Some((&before, &before_end)) = self.ranges.range(..=start).next_back() {
            if before_end >= start {
                start = before;
                end = end.max(before_end);
                self.ranges.remove(&before);
            }
        }
        while let Some((&next, &next_end)) = self.ranges.range(start..=end).next() {
            end = end.max(next_end);
            self.ranges.remove(&next);
        }
        self.ranges.insert(start, end);
    }

    /// Remove and return the dirty parts of `offset..offset + len`, widened to
    /// whole lines. Parts of a dirty range outside the request stay dirty.
    pub(crate) fn take(&mut self, offset: usize, len: usize) -> Vec<Range<usize>> {
        let Some(request) = line_range(offset, len) else {
            return Vec::new();
        };
        let mut overlapping = Vec::new();
        if let Some((&before, &before_end)) = self.ranges.range(..request.start).next_back() {
            if before_end > request.start {
                overlapping.push((before, before_end));
            }
        }
        overlapping.extend(
            self.ranges
                .range(request.start..request.end)
                .map(|(&start, &end)| (start, end)),
        );
        let mut taken = Vec::with_capacity(overlapping.len());
        for (start, end) in overlapping {
            self.ranges.remove(&start);
            if start < request.start {
                self.ranges.insert(start, request.start);
            }
            if end > request.end {
                self.ranges.insert(request.end, end);
            }
            taken.push(start.max(request.start)..end.min(request.end));
        }
        taken
    }

    /// Remove and return every dirty range.
    pub(crate) fn drain(&mut self) -> Vec<Range<usize>> {
        core::mem::take(&mut self.ranges)
            .into_iter()
            .map(|(start, end)| start..end)
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn ranges(&self) -> Vec<Range<usize>> {
        self.ranges
            .iter()
            .map(|(&start, &end)| start..end)
            .collect()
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

    /// `DirtyLines::take`, with pieces that meet at a piece boundary rejoined.
    pub(crate) fn take(&self, offset: usize, len: usize) -> Result<Vec<Range<usize>>> {
        let mut taken: Vec<Range<usize>> = Vec::new();
        self.for_each_piece(offset, len, |lines, offset, len| {
            for range in lines.take(offset, len) {
                match taken.last_mut() {
                    Some(last) if last.end == range.start => last.end = range.end,
                    _ => taken.push(range),
                }
            }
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
        assert_eq!(dirty.take(limit - 128, 256)?, vec![limit - 64..limit + 64]);
        for (span, base) in [
            (ShardedDirtyLines::FINE_SPAN, 0),
            (ShardedDirtyLines::SPAN, 8 * ShardedDirtyLines::SPAN),
        ] {
            dirty.mark(base + span - 64, 128)?;
            dirty.mark(base + 5 * span + 64, 64)?;
            assert_eq!(dirty.ranges()?.len(), 2);
            assert_eq!(dirty.take(base, 2 * span)?, vec![base + span - 64..base + span + 64]);
            assert_eq!(dirty.ranges()?.len(), 1);
            assert_eq!(dirty.take(base, 6 * span)?.len(), 1);
        }
        dirty.mark(10, 4000)?;
        dirty.set_fine_limit(0)?;
        assert_eq!(dirty.take(0, 8192)?, vec![0..4032]);
        Ok(())
    }

    #[test]
    fn take_of_nothing_is_empty() {
        let mut dirty = DirtyLines::default();
        dirty.mark(64, 64);
        assert!(dirty.take(64, 0).is_empty());
        assert_eq!(dirty.ranges(), vec![64..128]);
    }
}
