//! Switchable RAM finder for the isolated policy-store experiment.
use std::collections::BTreeMap;

use super::types::{Candidate, ObjectSource, Record, Result, TableMode, invalid};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FinderStats {
    pub scanned_candidates: u64,
    pub direct_reads: u64,
}

pub struct ObjectFinder {
    // None is the entire Off state: no retained object inventory.
    table: Option<BTreeMap<u64, Candidate>>,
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

impl ObjectFinder {
    pub fn new(mode: TableMode) -> Self {
        Self {
            table: match mode {
                TableMode::On => Some(BTreeMap::new()),
                TableMode::Off => None,
            },
            stats: FinderStats::default(),
            #[cfg(test)]
            fail_refresh_once: false,
        }
    }

    pub fn mode(&self) -> TableMode {
        if self.table.is_some() {
            TableMode::On
        } else {
            TableMode::Off
        }
    }

    pub fn resident_entries(&self) -> usize {
        self.table.as_ref().map_or(0, BTreeMap::len)
    }

    pub fn stats(&self) -> FinderStats {
        self.stats
    }
    pub fn reset_stats(&mut self) {
        self.stats = FinderStats::default();
    }

    pub fn set_mode(&mut self, source: &mut impl ObjectSource, mode: TableMode) -> Result<()> {
        require_quiescent(source)?;
        match mode {
            TableMode::Off => self.table = None,
            TableMode::On => {
                let table = self.build(source)?;
                self.table = Some(table);
            }
        }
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
        let candidate = match &self.table {
            Some(table) => table.get(&id).copied(),
            None => self.streaming_best(source, id)?,
        };
        candidate
            .map(|candidate| self.validate(source, candidate))
            .transpose()
    }

    fn validate(&mut self, source: &mut impl ObjectSource, candidate: Candidate) -> Result<Record> {
        self.stats.direct_reads = self.stats.direct_reads.saturating_add(1);
        let record = source.read_at(candidate.offset)?;
        if record != candidate.record {
            return Err(invalid("stale or inconsistent object descriptor"));
        }
        Ok(record)
    }

    fn build(&mut self, source: &mut impl ObjectSource) -> Result<BTreeMap<u64, Candidate>> {
        let mut table = BTreeMap::<u64, Candidate>::new();
        source.scan(&mut |candidate| {
            self.stats.scanned_candidates = self.stats.scanned_candidates.saturating_add(1);
            let slot = table.entry(candidate.record.id).or_insert(candidate);
            if candidate.record.version > slot.record.version {
                *slot = candidate;
            }
            Ok(())
        })?;
        for (&id, slot) in &mut table {
            // Validate ties at the final maximum, independent of scan order.
            *slot = self
                .streaming_best(source, id)?
                .ok_or_else(|| invalid("object disappeared during table construction"))?;
            self.validate(source, *slot)?;
        }
        Ok(table)
    }

    fn streaming_best(
        &mut self,
        source: &mut impl ObjectSource,
        id: u64,
    ) -> Result<Option<Candidate>> {
        let mut maximum: Option<u64> = None;
        source.scan(&mut |candidate| {
            self.stats.scanned_candidates = self.stats.scanned_candidates.saturating_add(1);
            if candidate.record.id == id {
                maximum = Some(maximum.map_or(candidate.record.version, |v| {
                    v.max(candidate.record.version)
                }));
            }
            Ok(())
        })?;
        let Some(version) = maximum else {
            return Ok(None);
        };
        let mut best: Option<Candidate> = None;
        source.scan(&mut |candidate| {
            self.stats.scanned_candidates = self.stats.scanned_candidates.saturating_add(1);
            if candidate.record.id != id || candidate.record.version != version {
                return Ok(());
            }
            if let Some(previous) = best {
                if candidate.record != previous.record {
                    return Err(invalid("conflicting highest object versions"));
                }
                if candidate.offset < previous.offset {
                    best = Some(candidate);
                }
            } else {
                best = Some(candidate);
            }
            Ok(())
        })?;
        if best.is_none() {
            return Err(invalid("selected version disappeared during scan"));
        }
        Ok(best)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Source {
        candidates: Vec<Candidate>,
        disk: BTreeMap<u64, Record>,
        quiet: bool,
        fail_scan: bool,
    }
    impl Source {
        fn new() -> Self {
            Self {
                candidates: vec![],
                disk: BTreeMap::new(),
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
        let mut finder = ObjectFinder::new(TableMode::Off);
        assert_eq!(finder.stats(), FinderStats::default());
        for version in 2..8 {
            source.add(u64::MAX, version, version * 1000);
            for mode in [TableMode::On, TableMode::Off, TableMode::On, TableMode::Off] {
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

    #[test]
    fn counters_distinguish_direct_reads_from_streaming() {
        let mut source = Source::new();
        source.add(u64::MAX, 0, 10);
        let mut finder = ObjectFinder::new(TableMode::On);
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
        let mut finder = ObjectFinder::new(TableMode::On);
        finder.refresh(&mut source).unwrap();
        source.add(1, 2, 20);
        assert_eq!(finder.lookup(&mut source, 1).unwrap().unwrap().version, 1);
        finder.refresh(&mut source).unwrap();
        assert_eq!(finder.lookup(&mut source, 1).unwrap().unwrap().version, 2);
        for mode in [TableMode::On, TableMode::Off] {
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
                let mut finder = ObjectFinder::new(TableMode::Off);
                if obsolete {
                    assert_eq!(finder.lookup(&mut source, 1).unwrap().unwrap().version, 2);
                    finder.set_mode(&mut source, TableMode::On).unwrap();
                    assert_eq!(finder.lookup(&mut source, 1).unwrap().unwrap().version, 2);
                } else {
                    assert!(finder.lookup(&mut source, 1).is_err());
                    assert!(finder.set_mode(&mut source, TableMode::On).is_err());
                    assert_eq!(finder.mode(), TableMode::Off);
                }
            }
        }
        let mut source = Source::new();
        source.add(1, 1, 30);
        source.add(1, 1, 10);
        for mode in [TableMode::Off, TableMode::On] {
            let mut finder = ObjectFinder::new(mode);
            finder.refresh(&mut source).unwrap();
            source.disk.remove(&30);
            assert!(finder.lookup(&mut source, 1).unwrap().is_some());
        }
    }

    #[test]
    fn failures_preserve_table_and_quiescence_is_required() {
        let mut source = Source::new();
        source.add(1, 1, 10);
        let mut finder = ObjectFinder::new(TableMode::On);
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
}
