//! Indexed RAM finder for the isolated policy-store experiment.
use super::types::{Candidate, ObjectSource, Record, Result, invalid};

#[path = "finder/indexed.rs"]
mod indexed;
#[path = "finder/stream_selection.rs"]
mod stream_selection;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FinderStats {
    pub scanned_candidates: u64,
    pub direct_reads: u64,
}

#[derive(Default)]
pub struct ObjectFinder {
    index: indexed::Indexed,
    stats: FinderStats,
    #[cfg(test)]
    fail_refresh_once: bool,
}

fn require_quiescent(source: &impl ObjectSource) -> Result<()> {
    if !source.quiescent() {
        return Err(invalid("object finder requires a quiescent source"));
    }
    Ok(())
}

fn validate(
    source: &mut impl ObjectSource,
    stats: &mut FinderStats,
    candidate: Candidate,
) -> Result<Record> {
    stats.direct_reads = stats.direct_reads.saturating_add(1);
    let record = source.read_at(candidate.offset)?;
    if record != candidate.record {
        return Err(invalid("stale or inconsistent object descriptor"));
    }
    Ok(record)
}

impl ObjectFinder {
    pub fn resident_entries(&self) -> usize {
        self.index.resident_entries()
    }

    pub fn stats(&self) -> FinderStats {
        self.stats
    }
    pub fn reset_stats(&mut self) {
        self.stats = FinderStats::default();
    }

    pub fn refresh(&mut self, source: &mut impl ObjectSource) -> Result<()> {
        require_quiescent(source)?;
        #[cfg(test)]
        if std::mem::take(&mut self.fail_refresh_once) {
            return Err(invalid("injected index refresh failure"));
        }
        self.index = indexed::Indexed::build(source, &mut self.stats)?;
        Ok(())
    }

    #[cfg(test)]
    pub fn fail_next_refresh_for_test(&mut self) {
        self.fail_refresh_once = true;
    }

    pub fn lookup(&mut self, source: &mut impl ObjectSource, id: u64) -> Result<Option<Record>> {
        require_quiescent(source)?;
        self.index
            .lookup(id)
            .map(|candidate| validate(source, &mut self.stats, candidate))
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Source {
        candidates: Vec<Candidate>,
        disk: HashMap<u64, Record>,
        quiet: bool,
        fail_scan: bool,
    }
    impl Source {
        fn new() -> Self {
            Self {
                candidates: vec![],
                disk: HashMap::new(),
                quiet: true,
                fail_scan: false,
            }
        }
        fn add(&mut self, id: u64, version: u64, offset: u64) {
            let record = Record {
                id,
                version,
                tx: version + 10,
                fields: [version, 42],
            };
            self.candidates.push(Candidate { offset, record });
            self.disk.insert(offset, record);
        }
    }
    impl ObjectSource for Source {
        fn scan(&mut self, visitor: &mut dyn FnMut(Candidate) -> Result<()>) -> Result<()> {
            for &candidate in &self.candidates {
                visitor(candidate)?;
            }
            if self.fail_scan {
                return Err(invalid("injected scan failure"));
            }
            Ok(())
        }
        fn read_at(&mut self, offset: u64) -> Result<Record> {
            self.disk
                .get(&offset)
                .copied()
                .ok_or_else(|| invalid("missing offset"))
        }
        fn quiescent(&self) -> bool {
            self.quiet
        }
    }

    #[test]
    fn aliases_updates_and_sparse_ids() {
        let mut source = Source::new();
        source.add(u64::MAX, 1, 100);
        source.add(7, 1, 200);
        let mut finder = ObjectFinder::default();
        assert_eq!(finder.stats(), FinderStats::default());
        for version in 2..8 {
            source.add(u64::MAX, version, version * 1000);
            finder.refresh(&mut source).unwrap();
            assert_eq!(finder.resident_entries(), 2);
            let a = finder.lookup(&mut source, u64::MAX).unwrap().unwrap();
            let b = finder.lookup(&mut source, u64::MAX).unwrap().unwrap();
            assert_eq!(a, b);
            assert_eq!(a.version, version);
            assert_eq!(finder.lookup(&mut source, 9).unwrap(), None);
        }
        finder.reset_stats();
        assert_eq!(finder.stats(), FinderStats::default());
    }

    #[test]
    fn lookup_uses_direct_reads_without_scanning() {
        let mut source = Source::new();
        source.add(u64::MAX, 0, 10);
        let mut finder = ObjectFinder::default();
        finder.refresh(&mut source).unwrap();
        finder.reset_stats();
        // A live lookup must not consult the scan stream, even if it fails.
        source.fail_scan = true;
        assert!(finder.lookup(&mut source, u64::MAX).unwrap().is_some());
        assert!(finder.lookup(&mut source, 0).unwrap().is_none());
        assert_eq!(
            finder.stats(),
            FinderStats {
                scanned_candidates: 0,
                direct_reads: 1
            }
        );
    }

    #[test]
    fn explicit_refresh_and_direct_validation() {
        let mut source = Source::new();
        source.add(1, 1, 10);
        let mut finder = ObjectFinder::default();
        finder.refresh(&mut source).unwrap();
        source.add(1, 2, 20);
        assert_eq!(finder.lookup(&mut source, 1).unwrap().unwrap().version, 1);
        finder.refresh(&mut source).unwrap();
        assert_eq!(finder.lookup(&mut source, 1).unwrap().unwrap().version, 2);
        for field in 0..4 {
            let original = source.disk[&20];
            let record = source.disk.get_mut(&20).unwrap();
            match field {
                0 => record.id += 1,
                1 => record.version += 1,
                2 => record.tx += 1,
                _ => record.fields[0] += 1,
            }
            assert!(finder.lookup(&mut source, 1).is_err());
            source.disk.insert(20, original);
        }
        source.disk.remove(&20);
        assert!(finder.lookup(&mut source, 1).is_err());
    }

    #[test]
    fn conflicts_in_every_order_and_deterministic_duplicates() {
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            for (tx_conflict, obsolete) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                let mut source = Source::new();
                source.add(1, 1, 30);
                source.add(1, 1, 10);
                source.add(1, if obsolete { 2 } else { 0 }, 20);
                if tx_conflict {
                    source.candidates[1].record.tx += 1;
                } else {
                    source.candidates[1].record.fields[1] += 1;
                }
                let originals = source.candidates.clone();
                source.candidates = order.map(|i| originals[i]).to_vec();
                let mut finder = ObjectFinder::default();
                if obsolete {
                    finder.refresh(&mut source).unwrap();
                    assert_eq!(finder.lookup(&mut source, 1).unwrap().unwrap().version, 2);
                } else {
                    assert!(finder.refresh(&mut source).is_err());
                    assert_eq!(finder.resident_entries(), 0);
                }
            }
        }
        let mut source = Source::new();
        source.add(1, 1, 30);
        source.add(1, 1, 10);
        let mut finder = ObjectFinder::default();
        finder.refresh(&mut source).unwrap();
        source.disk.remove(&30);
        assert!(finder.lookup(&mut source, 1).unwrap().is_some());
    }

    #[test]
    fn counters_quiescence_and_refresh_hook() {
        let mut source = Source::new();
        source.add(1, 1, 10);
        let mut finder = ObjectFinder::default();
        finder.refresh(&mut source).unwrap();
        finder.reset_stats();
        assert!(finder.lookup(&mut source, 1).unwrap().is_some());
        assert_eq!(finder.stats().direct_reads, 1);
        assert_eq!(finder.stats().scanned_candidates, 0);
        finder.fail_next_refresh_for_test();
        let entries = finder.resident_entries();
        assert!(finder.refresh(&mut source).is_err());
        assert_eq!(finder.resident_entries(), entries);
        finder.refresh(&mut source).unwrap();
        source.quiet = false;
        let before = finder.stats();
        assert!(finder.lookup(&mut source, 1).is_err());
        assert!(finder.refresh(&mut source).is_err());
        assert_eq!(finder.stats(), before);
        assert_eq!(finder.resident_entries(), entries);
    }

    #[test]
    fn failed_refresh_preserves_descriptors() {
        let mut source = Source::new();
        source.add(1, 1, 10);
        let mut finder = ObjectFinder::default();
        finder.refresh(&mut source).unwrap();
        source.add(2, 1, 20);
        source.fail_scan = true;
        assert!(finder.refresh(&mut source).is_err());
        assert_eq!(finder.resident_entries(), 1);
        assert!(finder.lookup(&mut source, 1).unwrap().is_some());
        assert!(finder.lookup(&mut source, 2).unwrap().is_none());
    }
}
