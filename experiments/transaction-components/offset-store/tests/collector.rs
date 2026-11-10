use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use transaction_offset_store::*;

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "offset-gc-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn store(&self) -> PathBuf {
        self.0.join("store")
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
const NODES: [InitialNode; 4] = [
    InitialNode {
        value: 10,
        references: [Some(1), Some(2)],
    },
    InitialNode {
        value: 20,
        references: [Some(0), None],
    },
    InitialNode {
        value: 30,
        references: [Some(1), Some(1)],
    },
    InitialNode {
        value: 99,
        references: [None, None],
    },
];
fn create<A: Addressing>(p: &Path) -> GraphStore<A> {
    GraphStore::create(p, &NODES, &[(7, 0), (8, 2)]).unwrap()
}
fn verify<A: Addressing>(store: &mut GraphStore<A>) {
    let a = store.root(7, RootKind::Host).unwrap();
    let record = store.read(&a).unwrap();
    assert_eq!((record.identity, record.value), (1, 10));
    let b = store.child(&a, 0, RootKind::Local).unwrap().unwrap();
    assert_eq!(
        (
            store.read(&b).unwrap().identity,
            store.read(&b).unwrap().value
        ),
        (2, 20)
    );
    let back = store.child(&b, 0, RootKind::Register).unwrap().unwrap();
    assert_eq!(a.raw_reference(), back.raw_reference());
    let c = store.child(&a, 1, RootKind::OperandStack).unwrap().unwrap();
    assert_eq!(store.read(&c).unwrap().value, 30);
    let b_alias = store.child(&c, 1, RootKind::Host).unwrap().unwrap();
    assert_eq!(b.raw_reference(), b_alias.raw_reference());
    let other = store.root(8, RootKind::Local).unwrap();
    assert_eq!(c.raw_reference(), other.raw_reference());
}
fn extent_count(p: &Path) -> usize {
    fs::read_dir(p)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_str().unwrap().starts_with("heap-"))
        .count()
}
fn relocation<A: Addressing>() {
    let t = Temp::new();
    let mut store = create::<A>(&t.store());
    let mut aliases = Vec::new();
    let a = store.root(7, RootKind::Local).unwrap();
    for kind in [
        RootKind::Local,
        RootKind::OperandStack,
        RootKind::Register,
        RootKind::Host,
    ] {
        aliases.push(store.duplicate_root(&a, kind).unwrap());
    }
    let b = store.child(&a, 0, RootKind::Host).unwrap().unwrap();
    store.retain(100, &[&a, &b]).unwrap();
    let before = a.raw_reference();
    let old_b = b.raw_reference();
    for _ in 0..5 {
        store.reset_stats();
        let report = store.collect().unwrap();
        assert_eq!(report.copied_objects, 3);
        assert_eq!(report.removed_extents, 1);
        assert_eq!(
            store.stats().recovery_records_scanned,
            0,
            "GC uses its copy plan, not a second disk scan"
        );
        for alias in &aliases {
            assert_eq!(alias.raw_reference(), a.raw_reference());
            assert_eq!(store.read(alias).unwrap().identity, 1);
        }
        let retained = store.retained_root(100, 1, RootKind::Host).unwrap();
        assert_eq!(retained.raw_reference(), b.raw_reference());
        if A::REQUIREMENTS == RelocationRequirements::RewriteAtSafepoint {
            assert_ne!(before, a.raw_reference());
            assert_ne!(old_b, b.raw_reference());
            assert!(report.rewritten_live_slots >= 6);
            assert_eq!(report.rewritten_field_references, 5);
            assert_eq!(store.resident_object_entries(), 0);
        } else {
            assert_eq!(before, a.raw_reference());
            assert_eq!(report.rewritten_live_slots, 0);
            assert_eq!(report.rewritten_field_references, 0);
            assert_eq!(store.resident_object_entries(), 3);
        }
        verify(&mut store);
        assert_eq!(extent_count(&t.store()), 1);
    }
    drop(store);
    let mut store = GraphStore::<A>::open(&t.store()).unwrap();
    verify(&mut store);
    let e = store.retained_root(100, 0, RootKind::Host).unwrap();
    assert_eq!(store.read(&e).unwrap().value, 10);
    store.reset_stats();
    let a = store.root(7, RootKind::Host).unwrap();
    assert_eq!(store.read(&a).unwrap().value, 10);
    assert_eq!(store.stats().direct_reads, 1);
    assert_eq!(store.stats().recovery_records_scanned, 0);
}
fn root_lifetimes<A: Addressing>() {
    let t = Temp::new();
    let mut store = create::<A>(&t.store());
    let a = store.root(7, RootKind::Register).unwrap();
    store.retain(1, &[&a]).unwrap();
    store.set_durable_root(7, None).unwrap();
    store.set_durable_root(8, None).unwrap();
    drop(a);
    assert_eq!(
        store.collect().unwrap().copied_objects,
        3,
        "E roots retain the complete graph"
    );
    let e = store.retained_root(1, 0, RootKind::Host).unwrap();
    store.release_retained(1).unwrap();
    assert_eq!(
        store.collect().unwrap().copied_objects,
        3,
        "live RAM aliases retain objects without durable roots"
    );
    assert_eq!(store.read(&e).unwrap().value, 10);
    drop(e);
    assert_eq!(store.collect().unwrap().copied_objects, 0);
    assert_eq!(store.resident_object_entries(), 0);
    drop(store);
    let mut reopened = GraphStore::<A>::open(&t.store()).unwrap();
    assert!(reopened.root(7, RootKind::Host).is_err());
    assert_eq!(reopened.collect().unwrap().copied_objects, 0);
}
fn failure_steps<A: Addressing>() {
    let t = Temp::new();
    let mut store = create::<A>(&t.store());
    let a = store.root(7, RootKind::Register).unwrap();
    store.retain(1, &[&a]).unwrap();
    store.reset_stats();
    store.collect().unwrap();
    let maximum = store.stats().steps;
    assert!(maximum > 10);
    for step in 1..=maximum {
        let t = Temp::new();
        let mut store = create::<A>(&t.store());
        let a = store.root(7, RootKind::Register).unwrap();
        store.retain(1, &[&a]).unwrap();
        store.set_crash_after(step, false);
        assert!(store.collect().is_err(), "step={step}");
        assert!(
            store.read(&a).is_err(),
            "failed operation must quarantine RAM references"
        );
        drop(store);
        // Crash recovery itself can be interrupted repeatedly after its first
        // cleanup event, then must converge without losing any graph category.
        for _ in 0..3 {
            let _ = GraphStore::<A>::open_with_failure(&t.store(), Some(1), false);
        }
        let mut reopened = GraphStore::<A>::open(&t.store()).unwrap();
        verify(&mut reopened);
        let e = reopened.retained_root(1, 0, RootKind::Host).unwrap();
        assert_eq!(reopened.read(&e).unwrap().value, 10);
        reopened.collect().unwrap();
        verify(&mut reopened);
        assert_eq!(extent_count(&t.store()), 1);
    }
    println!("failure checkpoints tested: {maximum}");
}
fn actual_process_crashes<A: Addressing>(policy: &str) {
    let t = Temp::new();
    let mut store = create::<A>(&t.store());
    let a = store.root(7, RootKind::Register).unwrap();
    store.retain(1, &[&a]).unwrap();
    store.reset_stats();
    store.collect().unwrap();
    let maximum = store.stats().steps;
    drop(store);
    for step in 1..=maximum + 1 {
        let t = Temp::new();
        let mut store = create::<A>(&t.store());
        let a = store.root(7, RootKind::Register).unwrap();
        store.retain(1, &[&a]).unwrap();
        drop(store);
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "crash_worker"])
            .env("OFFSET_TEST_PATH", t.store())
            .env("OFFSET_TEST_STEP", step.to_string())
            .env("OFFSET_TEST_POLICY", policy)
            .output()
            .unwrap();
        // The child has no live RAM slots, so it may finish before maximum.
        assert!(
            matches!(output.status.code(), Some(0 | 86)),
            "{:?}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        for _ in 0..2 {
            let recovered = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "crash_worker"])
                .env("OFFSET_TEST_PATH", t.store())
                .env("OFFSET_TEST_STEP", "1")
                .env("OFFSET_TEST_POLICY", policy)
                .env("OFFSET_TEST_RECOVERY", "1")
                .output()
                .unwrap();
            assert_eq!(
                recovered.status.code(),
                Some(86),
                "recovery must reach an injected crash"
            );
        }
        let mut reopened = GraphStore::<A>::open(&t.store()).unwrap();
        verify(&mut reopened);
        let e = reopened.retained_root(1, 0, RootKind::Host).unwrap();
        assert_eq!(reopened.read(&e).unwrap().value, 10);
    }
    println!("subprocess GC crash checkpoints tested: {}", maximum + 1);
}
fn crash<A: Addressing>(p: &Path, step: usize) {
    if std::env::var_os("OFFSET_TEST_RECOVERY").is_some() {
        GraphStore::<A>::open_with_failure(p, Some(step), true).unwrap();
        return;
    }
    let mut s = GraphStore::<A>::open(p).unwrap();
    s.set_crash_after(step, true);
    s.collect().unwrap();
}
#[test]
#[ignore = "entry point for abrupt process exit tests"]
fn crash_worker() {
    let p = PathBuf::from(std::env::var_os("OFFSET_TEST_PATH").unwrap());
    let step = std::env::var("OFFSET_TEST_STEP").unwrap().parse().unwrap();
    match std::env::var("OFFSET_TEST_POLICY").unwrap().as_str() {
        #[cfg(feature = "address-offset")]
        "offset" => crash::<Offsets>(&p, step),
        #[cfg(feature = "address-object-table")]
        "table" => crash::<ObjectTable>(&p, step),
        _ => panic!("policy not compiled"),
    }
}
fn exclusive_open<A: Addressing>() {
    let t = Temp::new();
    let store = create::<A>(&t.store());
    assert!(GraphStore::<A>::open(&t.store()).is_err());
    drop(store);
    assert!(GraphStore::<A>::open(&t.store()).is_ok());
}
fn invalid_input<A: Addressing>() {
    let t = Temp::new();
    let bad = [InitialNode {
        value: 0,
        references: [Some(4), None],
    }];
    assert!(GraphStore::<A>::create(&t.store(), &bad, &[(1, 0)]).is_err());
    assert!(!t.store().exists());
    let mut store = create::<A>(&t.store());
    let a = store.root(7, RootKind::Host).unwrap();
    assert!(store.child(&a, 2, RootKind::Host).is_err());
    assert!(store.retain(1, &[&a]).is_ok());
    assert!(store.retain(1, &[&a]).is_err());
    assert!(store.release_retained(2).is_err());
    let t2 = Temp::new();
    let mut other = create::<A>(&t2.store());
    assert!(other.read(&a).is_err());
}
macro_rules! suite {
    ($module:ident, $policy:ty, $name:literal) => {
        mod $module {
            use super::*;
            #[test]
            fn preserves_graph_and_all_writable_slots() {
                relocation::<$policy>();
            }
            #[test]
            fn retained_and_volatile_root_lifetimes() {
                root_lifetimes::<$policy>();
            }
            #[test]
            fn every_io_boundary_and_repeated_recovery() {
                failure_steps::<$policy>();
            }
            #[test]
            fn abrupt_process_exit_at_every_gc_step() {
                actual_process_crashes::<$policy>($name);
            }
            #[test]
            fn writer_lock() {
                exclusive_open::<$policy>();
            }
            #[test]
            fn input_and_cross_store_validation() {
                invalid_input::<$policy>();
            }
        }
    };
}
#[cfg(feature = "address-offset")]
suite!(offsets, Offsets, "offset");
#[cfg(feature = "address-object-table")]
suite!(table, ObjectTable, "table");

#[cfg(feature = "address-offset")]
#[test]
fn direct_offsets_reject_unwritable_roots_without_mutating_storage() {
    let t = Temp::new();
    let mut store = create::<Offsets>(&t.store());
    let a = store.root(7, RootKind::Register).unwrap();
    let raw = a.raw_reference();
    let before = fs::read(t.store().join("journal")).unwrap();
    assert!(store.collect_with_read_only_roots(&[raw]).is_err());
    assert_eq!(store.read(&a).unwrap().value, 10);
    assert_eq!(fs::read(t.store().join("journal")).unwrap(), before);
    assert_eq!(extent_count(&t.store()), 1);
    store.collect().unwrap();
    assert!(
        store.read_reference(raw).is_err(),
        "old direct pointer must not silently resolve elsewhere"
    );
}
#[cfg(feature = "address-object-table")]
#[test]
fn object_table_accepts_read_only_roots_without_rewriter() {
    let t = Temp::new();
    let mut store = create::<ObjectTable>(&t.store());
    let a = store.root(7, RootKind::Host).unwrap();
    let raw = a.raw_reference();
    drop(a);
    store.set_durable_root(7, None).unwrap();
    store.set_durable_root(8, None).unwrap();
    let report = store.collect_with_read_only_roots(&[raw]).unwrap();
    assert_eq!(report.rewritten_live_slots, 0);
    assert_eq!(store.read_reference(raw).unwrap().value, 10);
}
#[cfg(all(feature = "address-offset", feature = "address-object-table"))]
#[test]
fn mismatched_policy_is_refused_before_recovery_mutates_files() {
    let t = Temp::new();
    drop(create::<Offsets>(&t.store()));
    let before = fs::read(t.store().join("journal")).unwrap();
    assert!(GraphStore::<ObjectTable>::open(&t.store()).is_err());
    assert_eq!(fs::read(t.store().join("journal")).unwrap(), before);
}

#[test]
fn extent_encoding_has_alignment_and_generation_checks() {
    assert!(Location::checked(0).is_err());
    assert!(Location::checked(EXTENT_BYTES | 1).is_err());
    let mut seen = BTreeSet::new();
    for extent in 1..8 {
        for byte in [0, 64, 128] {
            let p = Location::checked(extent * EXTENT_BYTES | byte).unwrap();
            assert_eq!(p.extent(), extent);
            assert_eq!(p.byte(), byte);
            assert!(seen.insert(p));
        }
    }
}

fn many_extents<A: Addressing>() {
    let temp = Temp::new();
    let nodes: Vec<_> = (0..200)
        .map(|index| InitialNode {
            value: index as i64,
            references: [Some((index + 1) % 200), Some((index + 199) % 200)],
        })
        .collect();
    let mut store = GraphStore::<A>::create(&temp.store(), &nodes, &[(1, 0)]).unwrap();
    let expected_extents = (200u64 * 64).div_ceil(EXTENT_BYTES) as usize;
    for _ in 0..3 {
        assert_eq!(extent_count(&temp.store()), expected_extents);
        assert_eq!(store.collect().unwrap().copied_objects, 200);
        let mut root = store.root(1, RootKind::OperandStack).unwrap();
        for value in 0..200 {
            assert_eq!(store.read(&root).unwrap().value, value);
            root = store.child(&root, 0, RootKind::Register).unwrap().unwrap();
        }
        assert_eq!(store.read(&root).unwrap().value, 0);
    }
    drop(store);
    let mut reopened = GraphStore::<A>::open(&temp.store()).unwrap();
    assert_eq!(reopened.collect().unwrap().copied_objects, 200);
    assert_eq!(extent_count(&temp.store()), expected_extents);
}
#[cfg(feature = "address-offset")]
#[test]
fn direct_graph_can_span_multiple_extents() {
    many_extents::<Offsets>();
}
#[cfg(feature = "address-object-table")]
#[test]
fn indexed_graph_can_span_multiple_extents() {
    many_extents::<ObjectTable>();
}

fn file_image(path: &Path) -> Vec<(String, Vec<u8>)> {
    let mut image: Vec<_> = fs::read_dir(path)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().to_str().unwrap().to_owned(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect();
    image.sort();
    image
}
fn partial_checkpoint_tails<A: Addressing>() {
    let original = Temp::new();
    let mut store = create::<A>(&original.store());
    let a = store.root(7, RootKind::Host).unwrap();
    let prefix = fs::read(original.store().join("journal")).unwrap();
    store.set_durable_root(99, Some(&a)).unwrap();
    drop(store);
    let full = fs::read(original.store().join("journal")).unwrap();
    let suffix = &full[prefix.len()..];
    for length in 1..=suffix.len() {
        let temp = Temp::new();
        fs::create_dir(temp.store()).unwrap();
        for (name, bytes) in file_image(&original.store()) {
            fs::write(temp.store().join(name), bytes).unwrap();
        }
        let mut bytes = prefix.clone();
        bytes.extend_from_slice(&suffix[..length]);
        fs::write(temp.store().join("journal"), bytes).unwrap();
        let mut recovered = GraphStore::<A>::open(&temp.store()).unwrap();
        verify(&mut recovered);
        assert_eq!(
            recovered.root(99, RootKind::Host).is_ok(),
            length == suffix.len()
        );
        assert_eq!(
            fs::metadata(temp.store().join("journal")).unwrap().len() as usize,
            if length == suffix.len() {
                full.len()
            } else {
                prefix.len()
            }
        );
    }
    println!("partial checkpoint tails tested: {}", suffix.len());
}
fn invalid_committed_data_refuses_before_mutation<A: Addressing>() {
    let temp = Temp::new();
    drop(create::<A>(&temp.store()));
    let mut heap = fs::read(temp.store().join("heap-1")).unwrap();
    heap[16] ^= 1;
    fs::write(temp.store().join("heap-1"), heap).unwrap();
    fs::write(temp.store().join("heap-99"), b"unpublished scratch data").unwrap();
    let mut journal = fs::read(temp.store().join("journal")).unwrap();
    journal.extend_from_slice(b"partial");
    fs::write(temp.store().join("journal"), journal).unwrap();
    let image = file_image(&temp.store());
    assert!(GraphStore::<A>::open(&temp.store()).is_err());
    assert_eq!(file_image(&temp.store()), image);
}
#[cfg(feature = "address-offset")]
#[test]
fn offset_partial_checkpoint_tails_select_complete_roots() {
    partial_checkpoint_tails::<Offsets>();
}
#[cfg(feature = "address-object-table")]
#[test]
fn indexed_partial_checkpoint_tails_select_complete_roots() {
    partial_checkpoint_tails::<ObjectTable>();
}
#[cfg(feature = "address-offset")]
#[test]
fn offset_corrupt_source_refuses_before_recovery_cleanup() {
    invalid_committed_data_refuses_before_mutation::<Offsets>();
}
#[cfg(feature = "address-object-table")]
#[test]
fn indexed_corrupt_source_refuses_before_recovery_cleanup() {
    invalid_committed_data_refuses_before_mutation::<ObjectTable>();
}

fn recovery_stabilizes_checkpoint_before_reclaim<A: Addressing>() {
    let temp = Temp::new();
    let mut store = create::<A>(&temp.store());
    let old = fs::read(temp.store().join("heap-1")).unwrap();
    store.collect().unwrap();
    drop(store);
    // Simulate a complete replacement checkpoint with cleanup unfinished. The
    // first recovery event must stabilize the journal, not delete the old heap.
    fs::write(temp.store().join("heap-1"), old).unwrap();
    assert!(GraphStore::<A>::open_with_failure(&temp.store(), Some(1), false).is_err());
    assert!(temp.store().join("heap-1").exists());
    let mut recovered = GraphStore::<A>::open(&temp.store()).unwrap();
    verify(&mut recovered);
    assert!(!temp.store().join("heap-1").exists());
}
fn full_length_torn_tail<A: Addressing>() {
    let temp = Temp::new();
    let mut store = create::<A>(&temp.store());
    let a = store.root(7, RootKind::Host).unwrap();
    let old = fs::read(temp.store().join("journal")).unwrap();
    store.set_durable_root(99, Some(&a)).unwrap();
    drop(store);
    let mut journal = fs::read(temp.store().join("journal")).unwrap();
    *journal.last_mut().unwrap() ^= 1;
    fs::write(temp.store().join("journal"), journal).unwrap();
    let mut recovered = GraphStore::<A>::open(&temp.store()).unwrap();
    verify(&mut recovered);
    assert!(recovered.root(99, RootKind::Host).is_err());
    assert_eq!(fs::read(temp.store().join("journal")).unwrap(), old);
}
#[cfg(feature = "address-offset")]
#[test]
fn offset_recovery_flushes_authority_before_delete() {
    recovery_stabilizes_checkpoint_before_reclaim::<Offsets>();
}
#[cfg(feature = "address-object-table")]
#[test]
fn indexed_recovery_flushes_authority_before_delete() {
    recovery_stabilizes_checkpoint_before_reclaim::<ObjectTable>();
}
#[cfg(feature = "address-offset")]
#[test]
fn offset_full_length_torn_final_append_recovers_old_complete_graph() {
    full_length_torn_tail::<Offsets>();
}
#[cfg(feature = "address-object-table")]
#[test]
fn indexed_full_length_torn_final_append_recovers_old_complete_graph() {
    full_length_torn_tail::<ObjectTable>();
}
