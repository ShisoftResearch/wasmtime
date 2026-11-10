//! File-backed research harness. This is not a Wasmtime configuration API.
mod engine;
mod features;
mod finder;
mod types;

use engine::DiskStore;
use finder::ObjectFinder;
use std::path::Path;
use std::time::Instant;
use types::{IoStats, LogMode, ObjectSource, Record, Result, TableMode, invalid};

pub const INITIAL: [Record; 2] = [
    Record {
        id: 1,
        version: 0,
        tx: 0,
        fields: [100, 2],
    },
    Record {
        id: 2,
        version: 0,
        tx: 0,
        fields: [200, 1],
    },
];

/// The coordinator refreshes an enabled index before returning from a write.
/// An accepted write followed by an index failure cannot become an abort.
struct PolicyStore {
    disk: DiskStore,
    finder: ObjectFinder,
    logging: LogMode,
    ready: bool,
}

impl PolicyStore {
    fn attach(disk: DiskStore, logging: LogMode, table: TableMode) -> Result<Self> {
        logging.ensure_compiled()?;
        table.ensure_compiled()?;
        let mut result = Self {
            disk,
            finder: ObjectFinder::new(table)?,
            logging,
            ready: false,
        };
        result.finder.refresh(&mut result.disk)?;
        result.ready = true;
        Ok(result)
    }

    fn create(path: &Path, logging: LogMode, table: TableMode) -> Result<Self> {
        logging.ensure_compiled()?;
        table.ensure_compiled()?;
        Self::attach(DiskStore::create(path, &INITIAL)?, logging, table)
    }

    fn open(path: &Path, logging: LogMode, table: TableMode) -> Result<Self> {
        logging.ensure_compiled()?;
        table.ensure_compiled()?;
        Self::attach(DiskStore::open(path)?, logging, table)
    }

    fn check_ready(&self) -> Result<()> {
        if !self.ready || !self.disk.quiescent() {
            return Err(invalid(
                "reopen the store to resolve an incomplete operation",
            ));
        }
        Ok(())
    }

    fn read(&mut self, id: u64) -> Result<Option<Record>> {
        self.check_ready()?;
        self.finder.lookup(&mut self.disk, id)
    }

    fn write(&mut self, updates: &[(u64, [u64; 2])]) -> Result<()> {
        self.check_ready()?;
        self.ready = false;
        self.disk.commit(self.logging, updates)?;
        self.finder.refresh(&mut self.disk)?;
        self.ready = true;
        Ok(())
    }

    fn abort(&mut self, updates: &[(u64, [u64; 2])]) -> Result<()> {
        self.check_ready()?;
        self.ready = false;
        self.disk.abort(self.logging, updates)?;
        self.finder.refresh(&mut self.disk)?;
        self.ready = true;
        Ok(())
    }

    fn set_table(&mut self, mode: TableMode) -> Result<()> {
        self.check_ready()?;
        self.finder.set_mode(&mut self.disk, mode)
    }

    fn set_logging(&mut self, mode: LogMode) -> Result<()> {
        self.check_ready()?;
        mode.ensure_compiled()?;
        self.logging = mode;
        Ok(())
    }

    fn values(&mut self) -> Result<[u64; 2]> {
        let a = self.read(1)?.ok_or_else(|| invalid("missing object 1"))?;
        let b = self
            .read(a.fields[1])?
            .ok_or_else(|| invalid("missing linked object"))?;
        if b.id != 2 || b.fields[1] != a.id {
            return Err(invalid("logical alias/cycle changed"));
        }
        Ok([a.fields[0], b.fields[0]])
    }

    fn transfer(&mut self, amount: u64) -> Result<()> {
        let [a, b] = self.values()?;
        let a = a
            .checked_sub(amount)
            .ok_or_else(|| invalid("insufficient funds"))?;
        let b = b
            .checked_add(amount)
            .ok_or_else(|| invalid("balance overflow"))?;
        self.write(&[(1, [a, 2]), (2, [b, 1])])
    }
}

fn csv(
    phase: &str,
    logging: LogMode,
    table: TableMode,
    operations: usize,
    elapsed: u128,
    io: IoStats,
    finder: finder::FinderStats,
    entries: usize,
) {
    println!(
        "{phase},{},{},{operations},{elapsed},{},{},{},{},{},{},{},{},{entries}",
        logging.name(),
        table.name(),
        io.data_bytes_written,
        io.value_log_bytes,
        io.metadata_log_bytes,
        io.syncs,
        io.bytes_read,
        io.records_scanned,
        finder.scanned_candidates,
        finder.direct_reads
    );
}

fn compare(path: &Path, transactions: usize, lookups: usize) -> Result<()> {
    std::fs::create_dir(path)?;
    println!(
        "phase,logging,object_table,operations,elapsed_ns,data_bytes,value_log_bytes,metadata_log_bytes,syncs,read_bytes,scanned_records,finder_candidates,direct_reads,resident_entries"
    );
    for &logging in LogMode::compiled() {
        for &table in TableMode::compiled() {
            let path = path.join(format!("{}-{}", logging.name(), table.name()));
            let mut store = PolicyStore::create(&path, logging, table)?;
            let cut = store.disk.capture_e()?;
            store.disk.set_crash_after(None);
            store.disk.reset_stats();
            store.finder.reset_stats();
            let start = Instant::now();
            for _ in 0..transactions {
                store.transfer(1)?;
            }
            let elapsed = start.elapsed().as_nanos();
            csv(
                "commit",
                logging,
                table,
                transactions,
                elapsed,
                store.disk.stats(),
                store.finder.stats(),
                store.finder.resident_entries(),
            );
            let expected = store.values()?;
            if expected != [100 - transactions as u64, 200 + transactions as u64] {
                return Err(invalid("comparison value mismatch"));
            }
            store.disk.reset_stats();
            store.finder.reset_stats();
            let start = Instant::now();
            for i in 0..lookups {
                let id = if i % 2 == 0 { 1 } else { 2 };
                let value = store.read(id)?.ok_or_else(|| invalid("missing lookup"))?;
                if value.fields[0] != expected[id as usize - 1] {
                    return Err(invalid("stale lookup"));
                }
            }
            csv(
                "lookup",
                logging,
                table,
                lookups,
                start.elapsed().as_nanos(),
                store.disk.stats(),
                store.finder.stats(),
                store.finder.resident_entries(),
            );
            store.disk.reset_stats();
            store.finder.reset_stats();
            let start = Instant::now();
            store.abort(&[(1, [999, 2]), (2, [999, 1])])?;
            csv(
                "abort",
                logging,
                table,
                1,
                start.elapsed().as_nanos(),
                store.disk.stats(),
                store.finder.stats(),
                store.finder.resident_entries(),
            );
            if store.values()? != expected {
                return Err(invalid("aborted comparison changed values"));
            }
            for initial in INITIAL {
                if store.disk.read_e(cut, initial.id)? != Some(initial) {
                    return Err(invalid("retained E changed"));
                }
            }
        }
    }
    Ok(())
}

fn preferred_scan_table() -> TableMode {
    *TableMode::compiled()
        .last()
        .expect("compiled finding policy")
}

fn table_schedule(initial: TableMode) -> Vec<TableMode> {
    if TableMode::compiled().len() == 2 {
        vec![
            initial,
            TableMode::Off,
            TableMode::On,
            TableMode::Off,
            TableMode::On,
        ]
    } else {
        vec![initial; 5]
    }
}

fn demo(path: &Path, logging: LogMode, table: TableMode) -> Result<()> {
    let mut store = PolicyStore::create(path, logging, table)?;
    let cut = store.disk.capture_e()?;
    for mode in table_schedule(table) {
        store.set_table(mode)?;
        store.transfer(1)?;
        let values = store.values()?;
        println!(
            "logging={} object-table={} resident-entries={} values={values:?}",
            store.logging.name(),
            store.finder.mode().name(),
            store.finder.resident_entries()
        );
    }
    for &mode in LogMode::compiled() {
        store.set_logging(mode)?;
        let before = store.values()?;
        store.abort(&[(1, [999, 2]), (2, [999, 1])])?;
        if store.values()? != before {
            return Err(invalid("aborted values became visible"));
        }
        store.transfer(1)?;
    }
    let expected = store.values()?;
    drop(store);
    let mut reopened =
        PolicyStore::open(path, LogMode::default_for_build(), preferred_scan_table())?;
    if reopened.values()? != expected || reopened.disk.read_e(cut, 1)? != Some(INITIAL[0]) {
        return Err(invalid("reopen mismatch"));
    }
    println!(
        "compiled-policy recovery values={expected:?}; retained E unchanged; object-table={}",
        preferred_scan_table().name()
    );
    Ok(())
}

fn fixed_run(path: &Path, logging: LogMode, table: TableMode, transactions: usize) -> Result<()> {
    let mut store = PolicyStore::create(path, logging, table)?;
    let cut = store.disk.capture_e()?;
    store.disk.reset_stats();
    for _ in 0..transactions {
        store.transfer(1)?;
        if store.finder.mode() != table
            || store.finder.resident_entries() != if table == TableMode::On { 2 } else { 0 }
        {
            return Err(invalid("object-table selection changed"));
        }
    }
    let expected = [100 - transactions as u64, 200 + transactions as u64];
    if store.values()? != expected {
        return Err(invalid("fixed recipe value mismatch"));
    }
    println!(
        "logging={} object-table={} resident-entries={} values={expected:?} value-log-bytes={}",
        logging.name(),
        table.name(),
        store.finder.resident_entries(),
        store.disk.stats().value_log_bytes
    );
    drop(store);
    let mut reopened = PolicyStore::open(path, logging, table)?;
    if reopened.values()? != expected || reopened.disk.read_e(cut, 1)? != Some(INITIAL[0]) {
        return Err(invalid("fixed recipe recovery mismatch"));
    }
    Ok(())
}

fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.as_slice() == ["policies"] {
        println!(
            "logging={}; object-table={}",
            LogMode::compiled()
                .iter()
                .map(|m| m.name())
                .collect::<Vec<_>>()
                .join(","),
            TableMode::compiled()
                .iter()
                .map(|m| m.name())
                .collect::<Vec<_>>()
                .join(",")
        );
        return Ok(());
    }
    if args.len() < 2 {
        return Err(invalid(
            "usage: policy-store run|demo NEW_DIR [--logging zero|redo|undo] [--object-table on|off]; run also accepts --transactions N; compare NEW_DIR [--transactions N] [--lookups N]",
        ));
    }
    let mut logging = LogMode::default_for_build();
    let mut table = TableMode::default_for_build();
    let mut transactions = 8usize;
    let mut lookups = 100usize;
    for pair in args[2..].chunks(2) {
        if pair.len() != 2 {
            return Err(invalid("flag needs a value"));
        }
        match (args[0].as_str(), pair[0].as_str()) {
            ("demo" | "run", "--logging") => logging = LogMode::parse(&pair[1])?,
            ("demo" | "run" | "inspect", "--object-table") => table = TableMode::parse(&pair[1])?,
            ("compare" | "run", "--transactions") => {
                transactions = pair[1]
                    .parse()
                    .map_err(|_| invalid("invalid transaction count"))?
            }
            ("compare", "--lookups") => {
                lookups = pair[1]
                    .parse()
                    .map_err(|_| invalid("invalid lookup count"))?
            }
            _ => return Err(invalid("unknown flag")),
        }
    }
    if transactions > 100 {
        return Err(invalid(
            "two-account fixture supports at most 100 withdrawals",
        ));
    }
    match args[0].as_str() {
        "inspect" => {
            let mut store = PolicyStore::open(Path::new(&args[1]), logging, table)?;
            let values = store.values()?;
            println!(
                "object-table={} resident-entries={} values={values:?}",
                table.name(),
                store.finder.resident_entries()
            );
            Ok(())
        }
        "demo" => demo(Path::new(&args[1]), logging, table),
        "run" => fixed_run(Path::new(&args[1]), logging, table, transactions),
        "compare" => compare(Path::new(&args[1]), transactions, lookups),
        _ => Err(invalid("unknown command")),
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;
