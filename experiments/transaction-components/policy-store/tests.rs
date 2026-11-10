use super::*;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "policy-store-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn child(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture(path: &Path, logging: LogMode, table: TableMode) -> (PolicyStore, u64) {
    let mut store = PolicyStore::create(path, logging, table).unwrap();
    let cut = store.disk.capture_e().unwrap();
    (store, cut)
}

fn assert_e(store: &mut PolicyStore, cut: u64) {
    for record in INITIAL {
        assert_eq!(store.disk.read_e(cut, record.id).unwrap(), Some(record));
    }
}

fn assert_table(store: &PolicyStore) {
    assert_eq!(
        store.finder.resident_entries(),
        if store.finder.mode() == TableMode::Off {
            0
        } else {
            2
        }
    );
}

#[test]
fn all_six_recipes_switch_off_on_and_preserve_aliases_and_e() {
    let temp = Temp::new();
    for &logging in LogMode::compiled() {
        for &table in TableMode::compiled() {
            let path = temp.child(&format!("{}-{}", logging.name(), table.name()));
            let (mut store, cut) = fixture(&path, logging, table);
            for (n, next_table) in table_schedule(table).into_iter().enumerate() {
                store.set_table(next_table).unwrap();
                assert_table(&store);
                let first_alias = store.read(1).unwrap().unwrap().id;
                store.transfer(1).unwrap();
                let alias = store.read(first_alias).unwrap().unwrap();
                assert_eq!(alias.id, first_alias);
                assert_eq!(alias.fields[0], 99 - n as u64);
                assert_eq!(store.values().unwrap(), [99 - n as u64, 201 + n as u64]);
                assert_table(&store);
                assert_e(&mut store, cut);
            }
            drop(store);
            for &reopen_table in TableMode::compiled().iter().rev() {
                // Different caller defaults must not reinterpret recorded protocols.
                let mut reopened =
                    PolicyStore::open(&path, LogMode::default_for_build(), reopen_table).unwrap();
                assert_eq!(reopened.values().unwrap(), [95, 205]);
                assert_table(&reopened);
                assert_e(&mut reopened, cut);
            }
        }
    }
}

#[test]
fn mixed_logging_reopen_and_explicit_abort() {
    let temp = Temp::new();
    let path = temp.child("mixed");
    let (mut store, cut) = fixture(&path, LogMode::default_for_build(), preferred_scan_table());
    let mut count = 0;
    for mode in [
        LogMode::Undo,
        LogMode::Redo,
        LogMode::Zero,
        LogMode::Redo,
        LogMode::Undo,
    ]
    .into_iter()
    .filter(|m| LogMode::compiled().contains(m))
    {
        store.set_logging(mode).unwrap();
        store.abort(&[(1, [999, 2]), (2, [999, 1])]).unwrap();
        assert_eq!(store.values().unwrap(), [100 - count, 200 + count]);
        store.transfer(1).unwrap();
        count += 1;
        store.set_table(TableMode::default_for_build()).unwrap();
        assert_eq!(store.values().unwrap(), [100 - count, 200 + count]);
        assert_e(&mut store, cut);
        drop(store);
        store =
            PolicyStore::open(&path, LogMode::default_for_build(), preferred_scan_table()).unwrap();
        assert_eq!(store.values().unwrap(), [100 - count, 200 + count]);
    }
}

#[test]
#[cfg(all(feature = "object-table-indexed", feature = "object-table-scan"))]
fn value_journal_accounting_is_real_and_zero_is_not_no_metadata() {
    let temp = Temp::new();
    for &mode in LogMode::compiled() {
        let (mut store, _) = fixture(&temp.child(mode.name()), mode, preferred_scan_table());
        store.disk.reset_stats();
        store.transfer(5).unwrap();
        let io = store.disk.stats();
        assert!(io.data_bytes_written > 0);
        assert!(io.metadata_log_bytes > 0);
        assert!(io.syncs > 0);
        if mode == LogMode::Zero {
            assert_eq!(io.value_log_bytes, 0);
        } else {
            assert!(io.value_log_bytes > 0);
        }
        store.set_table(TableMode::default_for_build()).unwrap();
        store.finder.reset_stats();
        store.disk.reset_stats();
        store.read(1).unwrap();
        assert_eq!(store.finder.stats().scanned_candidates, 0);
        let direct = store.disk.stats().bytes_read;
        store.set_table(TableMode::Off).unwrap();
        store.finder.reset_stats();
        store.disk.reset_stats();
        store.read(1).unwrap();
        assert!(store.finder.stats().scanned_candidates > 0);
        assert!(store.disk.stats().bytes_read > direct);
        assert_eq!(store.finder.resident_entries(), 0);
    }
}

#[test]
fn invalid_updates_never_become_a_commit() {
    let temp = Temp::new();
    for &mode in LogMode::compiled() {
        for (label, updates) in [
            ("unknown", vec![(9, [0, 0])]),
            ("duplicate", vec![(1, [1, 2]), (1, [2, 2])]),
        ] {
            let path = temp.child(&format!("{}-{label}", mode.name()));
            let (mut store, cut) = fixture(&path, mode, TableMode::default_for_build());
            assert!(store.write(&updates).is_err());
            assert!(store.read(1).is_err()); // Coordinator requires resolution.
            drop(store);
            let mut reopened = PolicyStore::open(&path, mode, preferred_scan_table()).unwrap();
            assert_eq!(reopened.values().unwrap(), [100, 200]);
            assert_e(&mut reopened, cut);
        }
    }
}

#[test]
#[cfg(feature = "object-table-indexed")]
fn accepted_commit_with_failed_index_refresh_blocks_until_reopen() {
    let temp = Temp::new();
    for &mode in LogMode::compiled() {
        let path = temp.child(mode.name());
        let (mut store, cut) = fixture(&path, mode, TableMode::default_for_build());
        store.finder.fail_next_refresh_for_test();
        assert!(store.transfer(5).is_err());
        // The file commit succeeded; a still-readable old COW descriptor must
        // not let the application mistake this failure for an ordinary abort.
        assert!(store.disk.quiescent());
        assert!(!store.ready);
        assert!(store.read(1).is_err());
        assert!(store.set_table(TableMode::Off).is_err());
        assert!(store.set_logging(LogMode::Zero).is_err());
        assert!(store.abort(&[(1, [999, 2])]).is_err());
        assert!(store.transfer(1).is_err());
        drop(store);
        let mut reopened =
            PolicyStore::open(&path, LogMode::default_for_build(), preferred_scan_table()).unwrap();
        assert_eq!(reopened.values().unwrap(), [95, 205]);
        assert_e(&mut reopened, cut);
        reopened.set_table(TableMode::On).unwrap();
        reopened.transfer(1).unwrap();
        assert_eq!(reopened.values().unwrap(), [94, 206]);
    }
}

fn child(
    path: &Path,
    mode: LogMode,
    table: TableMode,
    point: usize,
    action: &str,
) -> std::process::Output {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::crash_child", "--ignored", "--nocapture"])
        .env("POLICY_CHILD_DIR", path)
        .env("POLICY_CHILD_LOG", mode.name())
        .env("POLICY_CHILD_TABLE", table.name())
        .env("POLICY_CHILD_POINT", point.to_string())
        .env("POLICY_CHILD_ACTION", action)
        .output()
        .unwrap()
}

#[test]
#[ignore = "subprocess harness invoked by the crash matrix"]
fn crash_child() {
    let path = PathBuf::from(std::env::var_os("POLICY_CHILD_DIR").unwrap());
    let mode = LogMode::parse(&std::env::var("POLICY_CHILD_LOG").unwrap()).unwrap();
    let table = TableMode::parse(&std::env::var("POLICY_CHILD_TABLE").unwrap()).unwrap();
    let point: usize = std::env::var("POLICY_CHILD_POINT")
        .unwrap()
        .parse()
        .unwrap();
    match std::env::var("POLICY_CHILD_ACTION").unwrap().as_str() {
        "commit" => {
            let mut store = PolicyStore::open(&path, mode, table).unwrap();
            store.disk.set_crash_after(Some(point));
            store.transfer(5).unwrap();
        }
        "recover" => {
            DiskStore::open_with_crash(&path, Some(point)).unwrap();
        }
        _ => panic!("unknown child action"),
    }
}

#[test]
fn every_commit_io_boundary_then_repeated_recovery_crashes() {
    let temp = Temp::new();
    let mut commit_crashes = 0;
    let mut recovery_crashes = 0;
    for &mode in LogMode::compiled() {
        for &table in TableMode::compiled() {
            let (mut completed, _) = fixture(
                &temp.child(&format!("steps-{}-{}", mode.name(), table.name())),
                mode,
                table,
            );
            completed.disk.reset_stats();
            completed.disk.set_crash_after(None);
            completed.transfer(5).unwrap();
            let steps = completed.disk.stats().steps;
            assert!(steps > 0);
            drop(completed);
            for point in 1..=steps {
                let path = temp.child(&format!("crash-{}-{}-{point}", mode.name(), table.name()));
                let (store, cut) = fixture(&path, mode, table);
                drop(store);
                let status = child(&path, mode, table, point, "commit");
                assert_eq!(
                    status.status.code(),
                    Some(86),
                    "{mode:?} {table:?} point {point}: {}",
                    String::from_utf8_lossy(&status.stderr)
                );
                commit_crashes += 1;
                let oracle =
                    temp.child(&format!("oracle-{}-{}-{point}", mode.name(), table.name()));
                std::fs::create_dir(&oracle).unwrap();
                for file in ["home.v3", "journal.v3"] {
                    std::fs::copy(path.join(file), oracle.join(file)).unwrap();
                }
                let disk = DiskStore::open(&oracle).unwrap();
                let repair = disk.stats();
                let mut oracle = PolicyStore::attach(disk, mode, preferred_scan_table()).unwrap();
                let expected = oracle.values().unwrap();
                assert!(expected == [100, 200] || expected == [95, 205]);
                println!(
                    "RECOVERY,{},{},{point},{},{},{},{},{}",
                    mode.name(),
                    table.name(),
                    expected == [95, 205],
                    repair.recovery_bytes_written,
                    repair.syncs,
                    repair.bytes_read,
                    repair.steps
                );
                for _ in 0..3 {
                    let status = child(&path, mode, preferred_scan_table(), 1, "recover");
                    match status.status.code() {
                        Some(86) => recovery_crashes += 1,
                        Some(0) => break,
                        other => panic!(
                            "recovery {other:?}: {}",
                            String::from_utf8_lossy(&status.stderr)
                        ),
                    }
                }
                let mut reopened = PolicyStore::open(&path, mode, table).unwrap();
                let before = reopened.values().unwrap();
                assert_eq!(
                    before, expected,
                    "repeated recovery changed the selected outcome"
                );
                assert_e(&mut reopened, cut);
                for &next_table in TableMode::compiled().iter().rev() {
                    reopened.set_table(next_table).unwrap();
                    assert_table(&reopened);
                    assert_eq!(reopened.values().unwrap(), before);
                }
                for &next_mode in LogMode::compiled() {
                    reopened.set_logging(next_mode).unwrap();
                    reopened.transfer(1).unwrap();
                }
                assert_eq!(
                    reopened.values().unwrap(),
                    [
                        before[0] - LogMode::compiled().len() as u64,
                        before[1] + LogMode::compiled().len() as u64
                    ]
                );
                assert_e(&mut reopened, cut);
                drop(reopened);
                let mut final_open =
                    PolicyStore::open(&path, LogMode::default_for_build(), preferred_scan_table())
                        .unwrap();
                assert_eq!(
                    final_open.values().unwrap(),
                    [
                        before[0] - LogMode::compiled().len() as u64,
                        before[1] + LogMode::compiled().len() as u64
                    ]
                );
            }
        }
    }
    assert!(recovery_crashes > 0);
    println!("commit process exits={commit_crashes}; recovery process exits={recovery_crashes}");
}
