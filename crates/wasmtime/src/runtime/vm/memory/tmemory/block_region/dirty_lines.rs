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

    #[cfg(test)]
    pub(crate) fn ranges(&self) -> Vec<Range<usize>> {
        self.ranges
            .iter()
            .map(|(&start, &end)| start..end)
            .collect()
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
    fn take_of_nothing_is_empty() {
        let mut dirty = DirtyLines::default();
        dirty.mark(64, 64);
        assert!(dirty.take(64, 0).is_empty());
        assert_eq!(dirty.ranges(), vec![64..128]);
    }
}
