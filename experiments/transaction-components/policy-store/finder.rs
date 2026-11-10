//! Compile-time selectable RAM finder for the isolated policy-store experiment.
use super::types::{Candidate, ObjectSource, Record, Result, TableMode, invalid};

#[cfg(feature = "object-table-indexed")]
#[path = "finder/indexed.rs"]
mod indexed;
#[cfg(feature = "object-table-scan")]
#[path = "finder/scan.rs"]
mod scan;
#[path = "finder/stream_selection.rs"]
mod stream_selection;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FinderStats {
    pub scanned_candidates: u64,
    pub direct_reads: u64,
}

enum Policy {
    #[cfg(feature = "object-table-indexed")]
    Indexed(indexed::Indexed),
    #[cfg(feature = "object-table-scan")]
    Scan(scan::Scan),
}

pub struct ObjectFinder {
    policy: Policy,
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
    pub fn new(mode: TableMode) -> Result<Self> {
        mode.ensure_compiled()?;
        let policy = match mode {
            #[cfg(feature = "object-table-indexed")]
            TableMode::On => Policy::Indexed(indexed::Indexed::default()),
            #[cfg(feature = "object-table-scan")]
            TableMode::Off => Policy::Scan(scan::Scan),
            #[allow(unreachable_patterns)]
            _ => return Err(invalid("object finder policy is not compiled")),
        };
        Ok(Self {
            policy,
            stats: FinderStats::default(),
            #[cfg(test)]
            fail_refresh_once: false,
        })
    }

    pub fn mode(&self) -> TableMode {
        match &self.policy {
            #[cfg(feature = "object-table-indexed")]
            Policy::Indexed(_) => TableMode::On,
            #[cfg(feature = "object-table-scan")]
            Policy::Scan(_) => TableMode::Off,
        }
    }

    pub fn resident_entries(&self) -> usize {
        match &self.policy {
            #[cfg(feature = "object-table-indexed")]
            Policy::Indexed(policy) => policy.resident_entries(),
            #[cfg(feature = "object-table-scan")]
            Policy::Scan(_) => 0,
        }
    }

    pub fn stats(&self) -> FinderStats {
        self.stats
    }
    pub fn reset_stats(&mut self) {
        self.stats = FinderStats::default();
    }

    pub fn set_mode(&mut self, source: &mut impl ObjectSource, mode: TableMode) -> Result<()> {
        mode.ensure_compiled()?;
        require_quiescent(source)?;
        let policy = match mode {
            #[cfg(feature = "object-table-indexed")]
            TableMode::On => Policy::Indexed(indexed::Indexed::build(source, &mut self.stats)?),
            #[cfg(feature = "object-table-scan")]
            TableMode::Off => Policy::Scan(scan::Scan),
            #[allow(unreachable_patterns)]
            _ => return Err(invalid("object finder policy is not compiled")),
        };
        self.policy = policy;
        Ok(())
    }

    pub fn refresh(&mut self, source: &mut impl ObjectSource) -> Result<()> {
        #[cfg(test)]
        if std::mem::take(&mut self.fail_refresh_once) {
            return Err(invalid("injected index refresh failure"));
        }
        self.set_mode(source, self.mode())
    }

    #[cfg(test)]
    pub fn fail_next_refresh_for_test(&mut self) {
        self.fail_refresh_once = true;
    }

    pub fn lookup(&mut self, source: &mut impl ObjectSource, id: u64) -> Result<Option<Record>> {
        require_quiescent(source)?;
        let candidate = match &self.policy {
            #[cfg(feature = "object-table-indexed")]
            Policy::Indexed(policy) => policy.lookup(id),
            #[cfg(feature = "object-table-scan")]
            Policy::Scan(policy) => policy.lookup(source, &mut self.stats, id)?,
        };
        candidate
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
    fn aliases_updates_switches_and_sparse_ids() {
        let mut source = Source::new();
        source.add(u64::MAX, 1, 100);
        source.add(7, 1, 200);
        let mut finder = ObjectFinder::new(TableMode::default_for_build()).unwrap();
        assert_eq!(finder.stats(), FinderStats::default());
        for version in 2..8 {
            source.add(u64::MAX, version, version * 1000);
            for &mode in TableMode::compiled().iter().cycle().take(4) {
                finder.set_mode(&mut source, mode).unwrap();
                assert_eq!(
                    finder.resident_entries(),
                    if mode == TableMode::On { 2 } else { 0 }
                );
                let a = finder.lookup(&mut source, u64::MAX).unwrap().unwrap();
                let b = finder.lookup(&mut source, u64::MAX).unwrap().unwrap();
                assert_eq!(a, b);
                assert_eq!(a.version, version);
                assert_eq!(finder.lookup(&mut source, 9).unwrap(), None);
            }
        }
        finder.reset_stats();
        assert_eq!(finder.stats(), FinderStats::default());
    }

    #[cfg(all(feature = "object-table-indexed", feature = "object-table-scan"))]
    #[test]
    fn counters_distinguish_direct_reads_from_streaming() {
        let mut source = Source::new();
        source.add(u64::MAX, 0, 10);
        let mut finder = ObjectFinder::new(TableMode::On).unwrap();
        finder.refresh(&mut source).unwrap();
        finder.reset_stats();
        finder.lookup(&mut source, u64::MAX).unwrap();
        finder.lookup(&mut source, 0).unwrap();
        assert_eq!(
            finder.stats(),
            FinderStats {
                scanned_candidates: 0,
                direct_reads: 1
            }
        );
        finder.set_mode(&mut source, TableMode::Off).unwrap();
        finder.reset_stats();
        for _ in 0..2 {
            finder.lookup(&mut source, u64::MAX).unwrap();
        }
        assert_eq!(
            finder.stats(),
            FinderStats {
                scanned_candidates: 4,
                direct_reads: 2
            }
        );
        assert_eq!(finder.resident_entries(), 0);
    }

    #[test]
    fn explicit_refresh_and_direct_validation() {
        let mut source = Source::new();
        source.add(1, 1, 10);
        #[cfg(feature = "object-table-indexed")]
        {
            let mut finder = ObjectFinder::new(TableMode::On).unwrap();
            finder.refresh(&mut source).unwrap();
            source.add(1, 2, 20);
            assert_eq!(finder.lookup(&mut source, 1).unwrap().unwrap().version, 1);
            finder.refresh(&mut source).unwrap();
            assert_eq!(finder.lookup(&mut source, 1).unwrap().unwrap().version, 2);
        }
        #[cfg(not(feature = "object-table-indexed"))]
        source.add(1, 2, 20);
        for &mode in TableMode::compiled() {
            let mut finder = ObjectFinder::new(mode).unwrap();
            finder.set_mode(&mut source, mode).unwrap();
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
            let record = source.disk.remove(&20).unwrap();
            assert!(finder.lookup(&mut source, 1).is_err());
            source.disk.insert(20, record);
        }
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
                for &mode in TableMode::compiled() {
                    let mut finder = ObjectFinder::new(mode).unwrap();
                    if obsolete {
                        finder.refresh(&mut source).unwrap();
                        assert_eq!(finder.lookup(&mut source, 1).unwrap().unwrap().version, 2);
                    } else if mode == TableMode::On {
                        assert!(finder.refresh(&mut source).is_err());
                        assert_eq!(finder.resident_entries(), 0);
                    } else {
                        assert!(finder.lookup(&mut source, 1).is_err());
                    }
                }
            }
        }
        let mut source = Source::new();
        source.add(1, 1, 30);
        source.add(1, 1, 10);
        for &mode in TableMode::compiled() {
            let mut finder = ObjectFinder::new(mode).unwrap();
            finder.refresh(&mut source).unwrap();
            source.disk.remove(&30);
            assert!(finder.lookup(&mut source, 1).unwrap().is_some());
        }
    }

    #[cfg(all(feature = "object-table-indexed", feature = "object-table-scan"))]
    #[test]
    fn failures_preserve_table_and_quiescence_is_required() {
        let mut source = Source::new();
        source.add(1, 1, 10);
        let mut finder = ObjectFinder::new(TableMode::On).unwrap();
        finder.refresh(&mut source).unwrap();
        source.add(2, 1, 20);
        source.fail_scan = true;
        assert!(finder.refresh(&mut source).is_err());
        assert_eq!(finder.resident_entries(), 1);
        assert!(finder.lookup(&mut source, 1).unwrap().is_some());
        finder.set_mode(&mut source, TableMode::Off).unwrap();
        assert!(finder.set_mode(&mut source, TableMode::On).is_err());
        assert_eq!(finder.mode(), TableMode::Off);
        source.fail_scan = false;
        assert!(finder.lookup(&mut source, 2).unwrap().is_some());
        for mode in [TableMode::On, TableMode::Off] {
            finder.set_mode(&mut source, mode).unwrap();
            source.quiet = false;
            assert!(finder.lookup(&mut source, 1).is_err());
            assert!(finder.refresh(&mut source).is_err());
            assert!(finder.set_mode(&mut source, TableMode::On).is_err());
            assert!(finder.set_mode(&mut source, TableMode::Off).is_err());
            assert_eq!(finder.mode(), mode);
            source.quiet = true;
        }
    }
    #[test]
    fn compiled_policies_counters_quiescence_and_refresh_hook() {
        for &mode in TableMode::compiled() {
            let mut source = Source::new();
            source.add(1, 1, 10);
            let mut finder = ObjectFinder::new(mode).unwrap();
            finder.refresh(&mut source).unwrap();
            finder.reset_stats();
            assert!(finder.lookup(&mut source, 1).unwrap().is_some());
            assert_eq!(finder.stats().direct_reads, 1);
            assert_eq!(
                finder.stats().scanned_candidates,
                if mode == TableMode::On { 0 } else { 2 }
            );
            finder.fail_next_refresh_for_test();
            let entries = finder.resident_entries();
            assert!(finder.refresh(&mut source).is_err());
            assert_eq!(finder.mode(), mode);
            assert_eq!(finder.resident_entries(), entries);
            finder.refresh(&mut source).unwrap();
            source.quiet = false;
            let before = finder.stats();
            assert!(finder.lookup(&mut source, 1).is_err());
            assert!(finder.refresh(&mut source).is_err());
            for &target in TableMode::compiled() {
                assert!(finder.set_mode(&mut source, target).is_err());
                assert_eq!(finder.mode(), mode);
            }
            assert_eq!(finder.stats(), before);
        }
    }

    #[cfg(feature = "object-table-indexed")]
    #[test]
    fn indexed_failed_refresh_preserves_descriptors() {
        let mut source = Source::new();
        source.add(1, 1, 10);
        let mut finder = ObjectFinder::new(TableMode::On).unwrap();
        finder.refresh(&mut source).unwrap();
        source.add(2, 1, 20);
        source.fail_scan = true;
        assert!(finder.refresh(&mut source).is_err());
        assert_eq!(finder.mode(), TableMode::On);
        assert_eq!(finder.resident_entries(), 1);
        assert!(finder.lookup(&mut source, 1).unwrap().is_some());
        assert!(finder.lookup(&mut source, 2).unwrap().is_none());
    }

    #[cfg(not(all(feature = "object-table-indexed", feature = "object-table-scan")))]
    #[test]
    fn disabled_policy_rejected_without_touching_source_or_state() {
        struct Untouchable;
        impl ObjectSource for Untouchable {
            fn scan(&mut self, _: &mut dyn FnMut(Candidate) -> Result<()>) -> Result<()> {
                panic!("scan")
            }
            fn read_at(&mut self, _: u64) -> Result<Record> {
                panic!("read")
            }
            fn quiescent(&self) -> bool {
                panic!("quiescence")
            }
        }
        let mode = TableMode::default_for_build();
        let disabled = if mode == TableMode::On {
            TableMode::Off
        } else {
            TableMode::On
        };
        assert!(ObjectFinder::new(disabled).is_err());
        let mut source = Source::new();
        source.add(1, 1, 10);
        let mut finder = ObjectFinder::new(mode).unwrap();
        finder.refresh(&mut source).unwrap();
        let entries = finder.resident_entries();
        let stats = finder.stats();
        assert!(finder.set_mode(&mut Untouchable, disabled).is_err());
        assert_eq!(finder.mode(), mode);
        assert_eq!(finder.resident_entries(), entries);
        assert_eq!(finder.stats(), stats);
        assert!(finder.lookup(&mut source, 1).unwrap().is_some());
    }
}
