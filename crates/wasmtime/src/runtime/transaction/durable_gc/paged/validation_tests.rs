//! Complete checkpoint validation uses component encoders/decoders throughout.
use super::*;
use crate::prelude::*;
use alloc::{collections::BTreeMap, vec};

#[derive(Default)]
struct MemoryStore {
    pages: BTreeMap<GcPageRef, Vec<u8>>,
    next: u32,
    reads: Vec<GcPageRef>,
    fail_write: bool,
}

impl MemoryStore {
    fn write(&mut self, bytes: &[u8], kind: u32, epoch: u64) -> Result<GcPageRef> {
        ensure!(
            !self.fail_write,
            "injected validation fixture write failure"
        );
        self.next += 1;
        let reference = GcPageRef {
            incarnation_high: 1,
            incarnation_low: 2,
            region: 0,
            chunk: 0,
            block: self.next,
            generation: 1,
            offset: 0,
            len: (bytes.len() + FRAME_BYTES) as u32,
            stream: 1,
            txid: self.next,
            epoch,
            sequence: self.next as u64,
            checksum: super::super::checksum(bytes) as u32,
            kind,
        };
        self.pages.insert(reference, bytes.to_vec());
        Ok(reference)
    }
}

impl GcPageStore for MemoryStore {
    fn read_page(&mut self, reference: GcPageRef) -> Result<Vec<u8>> {
        self.reads.push(reference);
        reference.validate()?;
        let bytes = self
            .pages
            .get(&reference)
            .context("missing validation fixture page")?;
        ensure!(
            reference.len as usize == bytes.len() + FRAME_BYTES
                && reference.checksum == super::super::checksum(bytes) as u32,
            "bad validation fixture addressed checksum"
        );
        Ok(bytes.clone())
    }
    fn append_page(&mut self, bytes: &[u8]) -> Result<GcPageRef> {
        self.write(bytes, 0, 7)
    }
    fn publish(&mut self, bytes: &[u8]) -> Result<GcPageRef> {
        self.write(bytes, 1, 7)
    }
}

struct Graph;
impl GcGraph for Graph {
    type Error = &'static str;
    fn root_at(
        &mut self,
        _: GcView,
        cursor: u64,
        _: ReadBudget,
    ) -> core::result::Result<ScanRead, Self::Error> {
        Ok(match cursor {
            0 => ScanRead::Item {
                target: Some(1),
                next_cursor: 1,
                bytes: 8,
                work: 1,
            },
            1 => ScanRead::Item {
                target: Some(1 << 63),
                next_cursor: 2,
                bytes: 8,
                work: 1,
            },
            _ => ScanRead::End { bytes: 0, work: 1 },
        })
    }
    fn edge_at(
        &mut self,
        _: GcView,
        _: u64,
        _: u64,
        _: ReadBudget,
    ) -> core::result::Result<ScanRead, Self::Error> {
        Ok(ScanRead::End { bytes: 0, work: 1 })
    }
}

fn fixture() -> (PagedDurableGc, MemoryStore) {
    let mut gc = PagedDurableGc::new(
        7,
        GcView::default(),
        0,
        b"unfinished E",
        PagedGcConfig::default(),
    )
    .unwrap();
    let mut store = MemoryStore::default();
    // Two distinct top-level branches: one fully scanned leaf, one pending
    // source whose graph edges have not been prepared/scanned at checkpoint.
    for _ in 0..4 {
        gc.slice(
            &mut Graph,
            &mut store,
            SliceBudget {
                edges: 1,
                bytes: 8,
                work: 1,
            },
        )
        .unwrap();
    }
    assert_eq!(gc.report().phase, GcPhase::Marking);
    assert_eq!((gc.report().discovered, gc.report().pending), (2, 1));
    for _ in 0..100 {
        if gc.flush_step(&mut store, MIN_FLUSH_BYTES).unwrap().done {
            assert!(!gc.complete());
            return (gc, store);
        }
    }
    panic!("partial checkpoint did not finish");
}

fn addressed_leaf(gc: &PagedDurableGc, store: &mut MemoryStore, key: u64) -> Link {
    let mut link = gc.committed.root.unwrap();
    for level in (0..LEVELS as u8).rev() {
        link = read_index(store, link, level, key).unwrap().children[nibble(key, level)].unwrap();
    }
    link
}

// Copy a single path with a deliberate deep fault. All new payloads/wrappers
// use existing component encoders; no wire offsets or parser are reproduced.
fn rewrite(
    gc: &mut PagedDurableGc,
    store: &mut MemoryStore,
    key: u64,
    target_level: Option<u8>,
    mut edit: impl FnMut(&mut MemoryStore, Link, Option<u8>, u64) -> Link,
) {
    fn path(
        store: &mut MemoryStore,
        link: Link,
        level: u8,
        base: u64,
        key: u64,
        target: Option<u8>,
        edit: &mut impl FnMut(&mut MemoryStore, Link, Option<u8>, u64) -> Link,
    ) -> Link {
        if target == Some(level) {
            return edit(store, link, Some(level), base);
        }
        let mut node = read_index(store, link, level, base).unwrap();
        let slot = nibble(key, level);
        let low = base | ((slot as u64) << (4 * u32::from(level)));
        let child = node.children[slot].unwrap();
        node.children[slot] = Some(if level == 0 {
            edit(store, child, None, low)
        } else {
            path(store, child, level - 1, low, key, target, edit)
        });
        Link {
            reference: store.append_page(&node.encode()).unwrap(),
            ..link
        }
    }
    gc.committed.root = Some(path(
        store,
        gc.committed.root.unwrap(),
        (LEVELS - 1) as u8,
        0,
        key,
        target_level,
        &mut edit,
    ));
    gc.manifest_ref = Some(store.publish(&gc.committed.encode()).unwrap());
}

fn change_leaf(
    gc: &mut PagedDurableGc,
    store: &mut MemoryStore,
    mut edit: impl FnMut(Leaf) -> Vec<u8>,
) {
    rewrite(gc, store, 0, None, |store, link, _, key| {
        let leaf = read_leaf(store, link, key).unwrap();
        Link {
            reference: store.append_page(&edit(leaf)).unwrap(),
            ..link
        }
    });
}

fn reject_after_shallow_recovery(gc: &PagedDurableGc, store: &mut MemoryStore) -> String {
    let cold =
        PagedDurableGc::recover_ref(store, gc.manifest_ref.unwrap(), PagedGcConfig::default())
            .unwrap();
    cold.validate_committed_storage(store)
        .unwrap_err()
        .to_string()
}

#[test]
fn committed_validation_accepts_unfinished_tree_and_ignores_dirty_overlay() {
    let (mut gc, mut store) = fixture();
    let complete = addressed_leaf(&gc, &mut store, 0);
    let pending = addressed_leaf(&gc, &mut store, (1u64 << 63) >> 8);
    assert!(!complete.pending && pending.pending);
    store.reads.clear();
    gc.validate_committed_storage(&mut store).unwrap();
    assert!(store.reads.contains(&complete.reference));
    assert!(store.reads.contains(&pending.reference));
    gc.discover(&mut store, 9000, false).unwrap();
    assert!(!gc.dirty.is_empty());
    gc.validate_committed_storage(&mut store).unwrap();
    assert_eq!(gc.committed.discovered, 2);
}

#[test]
fn committed_validation_rejects_missing_nonpending_branch_page() {
    let (gc, mut store) = fixture();
    let leaf = addressed_leaf(&gc, &mut store, 0);
    assert!(!leaf.pending);
    assert!(store.pages.remove(&leaf.reference).is_some());
    assert!(
        reject_after_shallow_recovery(&gc, &mut store).contains("missing validation fixture page")
    );
}

#[test]
fn committed_validation_rejects_leaf_cursor_flags_checksum_and_coverage() {
    for fault in ["cursor", "flags", "checksum", "coverage"] {
        let (mut gc, mut store) = fixture();
        change_leaf(&mut gc, &mut store, |mut leaf| {
            match fault {
                "cursor" => leaf.entries[2].cursor = 1,
                "flags" => leaf.entries[2].flags = ROOT,
                "coverage" => leaf.key += 1,
                "checksum" => {}
                _ => unreachable!(),
            }
            let mut bytes = leaf.encode();
            if fault == "checksum" {
                *bytes.last_mut().unwrap() ^= 1;
            }
            bytes
        });
        let error = reject_after_shallow_recovery(&gc, &mut store);
        assert!(
            error.contains(match fault {
                "cursor" | "flags" => "invalid GC mark/cursor",
                "checksum" => "GC metadata checksum mismatch",
                "coverage" => "GC leaf coverage mismatch",
                _ => unreachable!(),
            }),
            "{fault}: {error}"
        );
    }
}

#[test]
fn committed_validation_rejects_deep_summary_index_coverage_and_foreign_epoch() {
    for fault in ["summary", "coverage", "epoch"] {
        let (mut gc, mut store) = fixture();
        rewrite(
            &mut gc,
            &mut store,
            0,
            Some(0),
            |store, link, level, key| {
                let mut node = read_index(store, link, level.unwrap(), key).unwrap();
                match fault {
                    "summary" => node.children[0].as_mut().unwrap().live_count += 1,
                    "coverage" => node.prefix += 1,
                    "epoch" => {
                        let child = node.children[0].as_mut().unwrap();
                        let bytes = store.read_page(child.reference).unwrap();
                        child.reference = store.write(&bytes, 0, 8).unwrap();
                    }
                    _ => unreachable!(),
                }
                Link {
                    reference: store.append_page(&node.encode()).unwrap(),
                    ..link
                }
            },
        );
        let error = reject_after_shallow_recovery(&gc, &mut store);
        assert!(
            error.contains(match fault {
                "summary" => "GC index summary/count mismatch",
                "coverage" => "GC index coverage mismatch",
                "epoch" => "foreign epoch in committed GC storage",
                _ => unreachable!(),
            }),
            "{fault}: {error}"
        );
    }
}

#[test]
fn committed_validation_rejects_cyclic_physical_address_with_different_descriptor() {
    let (mut gc, mut store) = fixture();
    rewrite(
        &mut gc,
        &mut store,
        0,
        Some(0),
        |store, link, level, key| {
            let mut node = read_index(store, link, level.unwrap(), key).unwrap();
            node.children[0].as_mut().unwrap().reference = link.reference;
            let bytes = node.encode();
            // Serve a deliberately aliased address with another valid descriptor.
            // The component must reject physical reuse, not just equal full refs.
            let reference = GcPageRef {
                len: (bytes.len() + FRAME_BYTES) as u32,
                checksum: super::super::checksum(&bytes) as u32,
                ..link.reference
            };
            store.pages.insert(reference, bytes);
            Link { reference, ..link }
        },
    );
    assert!(
        reject_after_shallow_recovery(&gc, &mut store)
            .contains("cyclic or reused address in committed GC storage")
    );
}

#[test]
fn committed_validation_rejects_unpublished_and_poisoned_collectors() {
    let (mut gc, mut store) = fixture();
    let fresh =
        PagedDurableGc::new(7, GcView::default(), 0, &[], PagedGcConfig::default()).unwrap();
    assert!(fresh.validate_committed_storage(&mut store).is_err());
    gc.discover(&mut store, 9000, false).unwrap();
    store.fail_write = true;
    assert!(gc.flush_step(&mut store, MIN_FLUSH_BYTES).is_err());
    assert!(gc.report().requires_replay);
    let reads = store.reads.len();
    assert!(gc.validate_committed_storage(&mut store).is_err());
    assert_eq!(store.reads.len(), reads);
}
