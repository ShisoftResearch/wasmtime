use super::*;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;

#[derive(Clone, Default)]
struct MemoryStore {
    pages: BTreeMap<GcPageRef, Vec<u8>>,
    durable: BTreeMap<GcPageRef, Vec<u8>>,
    published: Option<GcPageRef>,
    next: u32,
    operations: usize,
    fail: Option<(usize, bool)>,
    reads: usize,
}
impl MemoryStore {
    fn write(&mut self, bytes: &[u8], kind: u32) -> Result<GcPageRef> {
        self.operations += 1;
        let fault = self.fail.filter(|(at, _)| *at == self.operations);
        if fault == Some((self.operations, false)) {
            crate::bail!("injected before write");
        }
        self.next += 1;
        let reference = GcPageRef {
            incarnation_high: 1,
            incarnation_low: 0,
            region: 0,
            chunk: 0,
            block: self.next,
            generation: 1,
            offset: 0,
            len: (bytes.len() + FRAME_BYTES) as u32,
            stream: 1,
            txid: self.next,
            epoch: 7,
            sequence: u64::from(self.next),
            checksum: super::super::checksum(bytes) as u32,
            kind,
        };
        self.pages.insert(reference, bytes.to_vec());
        if kind == 1 {
            self.published = Some(reference);
            self.durable = self.pages.clone();
        }
        if fault == Some((self.operations, true)) {
            crate::bail!("injected uncertain write");
        }
        Ok(reference)
    }
    fn crash(&mut self) {
        self.pages = self.durable.clone();
        self.fail = None;
    }
}
impl GcPageStore for MemoryStore {
    fn read_page(&mut self, reference: GcPageRef) -> Result<Vec<u8>> {
        self.reads += 1;
        let bytes = self
            .pages
            .get(&reference)
            .ok_or_else(|| crate::format_err!("missing page"))?;
        ensure!(
            super::super::checksum(bytes) as u32 == reference.checksum,
            "bad addressed checksum"
        );
        Ok(bytes.clone())
    }
    fn append_page(&mut self, bytes: &[u8]) -> Result<GcPageRef> {
        self.write(bytes, 0)
    }
    fn publish(&mut self, bytes: &[u8]) -> Result<GcPageRef> {
        self.write(bytes, 1)
    }
}

#[derive(Clone, Default)]
struct Graph {
    roots: Vec<u64>,
    edges: BTreeMap<u64, Vec<Option<u64>>>,
}
impl Graph {
    fn read(item: Option<Option<u64>>, cursor: u64, b: ReadBudget) -> ScanRead {
        if b.bytes < 8 || b.work == 0 {
            return ScanRead::Yield;
        }
        match item {
            Some(target) => ScanRead::Item {
                target,
                next_cursor: cursor + 1,
                bytes: 8,
                work: 1,
            },
            None => ScanRead::End { bytes: 8, work: 1 },
        }
    }
    fn oracle(&self) -> BTreeSet<u64> {
        let mut seen = BTreeSet::new();
        let mut todo = self.roots.clone();
        while let Some(id) = todo.pop() {
            if seen.insert(id) {
                todo.extend(self.edges[&id].iter().flatten().copied());
            }
        }
        seen
    }
}
impl GcGraph for Graph {
    type Error = &'static str;
    fn root_at(
        &mut self,
        _: GcView,
        cursor: u64,
        b: ReadBudget,
    ) -> core::result::Result<ScanRead, Self::Error> {
        Ok(Self::read(
            self.roots.get(cursor as usize).copied().map(Some),
            cursor,
            b,
        ))
    }
    fn edge_at(
        &mut self,
        _: GcView,
        id: u64,
        cursor: u64,
        b: ReadBudget,
    ) -> core::result::Result<ScanRead, Self::Error> {
        let edges = self.edges.get(&id).ok_or("missing source")?;
        Ok(Self::read(edges.get(cursor as usize).copied(), cursor, b))
    }
}
fn config() -> PagedGcConfig {
    PagedGcConfig {
        max_dirty_pages: Some(2),
        max_batch_work: 2,
    }
}
fn new_gc() -> PagedDurableGc {
    PagedDurableGc::new(
        7,
        GcView {
            generation: 3,
            publication_cut: 9,
            birth_frontier: u64::MAX,
        },
        42,
        b"runtime cut",
        config(),
    )
    .unwrap()
}
fn budget() -> SliceBudget {
    SliceBudget {
        edges: 1,
        bytes: 8,
        work: 1,
    }
}
fn flush(gc: &mut PagedDurableGc, store: &mut MemoryStore) -> usize {
    let mut pages = 0;
    for _ in 0..1000 {
        let r = gc.flush_step(store, MIN_FLUSH_BYTES).unwrap();
        assert!(r.bytes_written <= MIN_FLUSH_BYTES);
        pages += r.pages_written;
        if r.done {
            return pages;
        }
    }
    panic!("flush did not finish")
}
fn finish(gc: &mut PagedDurableGc, graph: &mut Graph, store: &mut MemoryStore) {
    for _ in 0..10000 {
        if gc.complete() {
            return;
        }
        let used = gc.slice(graph, store, budget()).unwrap();
        if gc.needs_flush() || used.edges == 0 {
            flush(gc, store);
        }
    }
    panic!("trace did not finish")
}
fn assert_live(gc: &PagedDurableGc, graph: &Graph, store: &mut MemoryStore) {
    let oracle = graph.oracle();
    let mut cursor = LiveCursor::default();
    let mut found = BTreeSet::new();
    while let Some(id) = gc.next_live(store, &mut cursor).unwrap() {
        assert!(found.insert(id));
    }
    assert_eq!(found, oracle);
    for id in oracle {
        assert!(gc.contains_live(store, id).unwrap());
    }
}

#[test]
fn rejects_unworkable_cache_and_partial_liveness() {
    assert!(PagedGcConfig::from_cache_bytes(16 * 1024, 1).is_err());
    let cfg = PagedGcConfig::from_cache_bytes(256 * 1024, 2).unwrap();
    assert!(PagedGcConfig::from_cache_bytes(192 * 1024, 2).is_ok());
    assert!(PagedGcConfig::minimum_cache_bytes() <= 192 * 1024);
    let gc = PagedDurableGc::new(7, GcView::default(), 0, &[], cfg).unwrap();
    assert!(gc.report().cache_bound_bytes.unwrap() <= 256 * 1024);
    assert!(
        PagedDurableGc::new(
            7,
            GcView::default(),
            0,
            &[],
            PagedGcConfig {
                max_dirty_pages: Some(1),
                max_batch_work: 1
            }
        )
        .is_err()
    );
    assert!(
        new_gc()
            .contains_live(&mut MemoryStore::default(), 0)
            .is_err()
    );
}

#[test]
fn config_changes_require_flush_and_release_old_capacity() {
    let wide = PagedGcConfig {
        max_dirty_pages: Some(8),
        max_batch_work: 100,
    };
    let mut gc = PagedDurableGc::new(7, GcView::default(), 0, &[], wide).unwrap();
    let mut graph = Graph {
        roots: vec![1],
        edges: BTreeMap::from([(1, vec![])]),
    };
    let mut store = MemoryStore::default();
    gc.slice(&mut graph, &mut store, budget()).unwrap();
    assert!(gc.set_config(config()).is_err());
    flush(&mut gc, &mut store);
    gc.set_config(config()).unwrap();
    assert_eq!(gc.dirty.capacity(), config().max_dirty_pages.unwrap());
    finish(&mut gc, &mut graph, &mut store);
}

#[test]
fn sparse_full_u64_identity_space_and_reopen() {
    let high = (1u64 << 63) + 256;
    let mut graph = Graph {
        roots: vec![0, high, 0],
        edges: BTreeMap::from([
            (0, vec![Some(high), Some(u64::MAX)]),
            (high, vec![Some(0)]),
            (u64::MAX, vec![]),
        ]),
    };
    let mut gc = new_gc();
    let mut store = MemoryStore::default();
    finish(&mut gc, &mut graph, &mut store);
    assert_eq!(gc.report().discovered, 3);
    assert_eq!(gc.report().pending, 0);
    assert!(gc.report().cache_peak_pages <= config().max_dirty_pages.unwrap() + LEVELS + 2);
    assert!(!gc.contains_live(&mut store, 1).unwrap());
    assert_live(&gc, &graph, &mut store);
    store.crash();
    let reference = store.published.unwrap();
    let recovered = PagedDurableGc::recover_ref(&mut store, reference, config()).unwrap();
    assert_eq!(recovered.context(), b"runtime cut");
    assert_eq!(recovered.allocation_floor(), 42);
    assert_eq!(recovered.view(), gc.view());
    assert_live(&recovered, &graph, &mut store);
}

#[test]
fn writes_only_changed_paths_and_bounded_flush_steps() {
    let roots: Vec<_> = (0..64u64).map(|n| n << 48).collect();
    let mut graph = Graph {
        edges: roots.iter().map(|id| (*id, vec![])).collect(),
        roots,
    };
    let mut gc = new_gc();
    let mut store = MemoryStore::default();
    while gc.report().phase == GcPhase::Roots {
        gc.slice(&mut graph, &mut store, budget()).unwrap();
        flush(&mut gc, &mut store);
    }
    assert_eq!(gc.report().discovered, 64);
    gc.slice(&mut graph, &mut store, budget()).unwrap();
    let old = store.published.unwrap();
    let old_work = gc.committed.work;
    let mut calls = 0;
    let mut pages = 0;
    loop {
        let r = gc.flush_step(&mut store, MIN_FLUSH_BYTES).unwrap();
        calls += 1;
        pages += r.pages_written;
        assert!(r.bytes_written <= MIN_FLUSH_BYTES);
        if r.done {
            break;
        }
        assert_eq!(store.published, Some(old));
        let restored = PagedDurableGc::recover_ref(&mut store, old, config()).unwrap();
        assert_eq!(restored.report().work, old_work);
    }
    assert!(calls > 1);
    assert_eq!(pages, LEVELS + 1); // 63 other leaves remain shared.
    gc.set_context(b"updated runtime cut").unwrap();
    assert_eq!(flush(&mut gc, &mut store), 0);
    finish(&mut gc, &mut graph, &mut store);
    assert_live(&gc, &graph, &mut store);
}

#[test]
fn every_append_and_manifest_failure_before_and_after_reopens_safely() {
    let graph = Graph {
        roots: vec![1],
        edges: BTreeMap::from([
            (1, vec![Some(1 << 40), Some(u64::MAX)]),
            (1 << 40, vec![Some(1)]),
            (u64::MAX, vec![Some(1 << 40)]),
        ]),
    };
    let mut baseline_store = MemoryStore::default();
    let mut baseline_gc = new_gc();
    flush(&mut baseline_gc, &mut baseline_store); // Known recovery anchor.
    let start = baseline_store.operations;
    finish(&mut baseline_gc, &mut graph.clone(), &mut baseline_store);
    let operations = baseline_store.operations;
    for after in [false, true] {
        for fail_at in start + 1..=operations {
            let mut store = MemoryStore::default();
            let mut gc = new_gc();
            let mut source = graph.clone();
            flush(&mut gc, &mut store);
            store.fail = Some((fail_at, after));
            let mut failed = false;
            for _ in 0..1000 {
                if gc.complete() {
                    break;
                }
                let used = gc.slice(&mut source, &mut store, budget()).unwrap();
                if gc.needs_flush() || used.edges == 0 {
                    loop {
                        match gc.flush_step(&mut store, MIN_FLUSH_BYTES) {
                            Err(_) => {
                                failed = true;
                                break;
                            }
                            Ok(r) if r.done => break,
                            _ => (),
                        }
                    }
                }
                if failed {
                    break;
                }
            }
            assert!(failed, "unreached operation {fail_at}");
            assert!(gc.report().requires_replay);
            assert!(gc.flush_step(&mut store, MIN_FLUSH_BYTES).is_err());
            store.crash();
            let reference = store.published.unwrap();
            let mut restored =
                PagedDurableGc::recover_ref(&mut store, reference, config()).unwrap();
            let twice = PagedDurableGc::recover_ref(&mut store, reference, config()).unwrap();
            assert_eq!(restored.report().work, twice.report().work);
            assert_eq!(restored.report().discovered, twice.report().discovered);
            finish(&mut restored, &mut source, &mut store);
            assert_live(&restored, &graph, &mut store);
        }
    }
}

#[test]
fn exhaustive_256_graphs_with_crash_after_every_published_prefix() {
    for a in 0..4 {
        for b in 0..4 {
            for c in 0..4 {
                for d in 0..4 {
                    let edge = |n| if n == 0 { None } else { Some(n) };
                    let mut graph = Graph {
                        roots: vec![1],
                        edges: BTreeMap::from([
                            (1, vec![edge(a), edge(b)]),
                            (2, vec![edge(c)]),
                            (3, vec![edge(d)]),
                        ]),
                    };
                    let mut gc = new_gc();
                    let mut store = MemoryStore::default();
                    flush(&mut gc, &mut store);
                    for _ in 0..100 {
                        if gc.complete() {
                            break;
                        }
                        gc.slice(&mut graph, &mut store, budget()).unwrap();
                        // Lose speculative work as well as testing every durable prefix.
                        if gc.report().buffered_work == 1 {
                            let reference = store.published.unwrap();
                            store.crash();
                            gc = PagedDurableGc::recover_ref(&mut store, reference, config())
                                .unwrap();
                            gc.slice(&mut graph, &mut store, budget()).unwrap();
                        }
                        flush(&mut gc, &mut store);
                        store.crash();
                        let reference = store.published.unwrap();
                        gc = PagedDurableGc::recover_ref(&mut store, reference, config()).unwrap();
                    }
                    assert!(gc.complete());
                    assert_live(&gc, &graph, &mut store);
                }
            }
        }
    }
}

#[test]
fn partial_large_array_cursor_survives_restart() {
    let mut slots = vec![None; 1000];
    slots[999] = Some(u64::MAX);
    let mut graph = Graph {
        roots: vec![7],
        edges: BTreeMap::from([(7, slots), (u64::MAX, vec![])]),
    };
    let mut gc = new_gc();
    let mut store = MemoryStore::default();
    for _ in 0..100 {
        gc.slice(&mut graph, &mut store, budget()).unwrap();
        if gc.needs_flush() {
            flush(&mut gc, &mut store);
        }
    }
    flush(&mut gc, &mut store);
    let position = gc.entry(&mut store, 7).unwrap().cursor;
    assert!(position > 0 && position < 1000);
    store.crash();
    let reference = store.published.unwrap();
    let mut restored = PagedDurableGc::recover_ref(&mut store, reference, config()).unwrap();
    assert_eq!(restored.entry(&mut store, 7).unwrap().cursor, position);
    finish(&mut restored, &mut graph, &mut store);
    assert_live(&restored, &graph, &mut store);
}

#[test]
fn recovery_and_lookup_reject_missing_or_corrupt_references() {
    let mut graph = Graph {
        roots: vec![1],
        edges: BTreeMap::from([(1, vec![])]),
    };
    let mut gc = new_gc();
    let mut store = MemoryStore::default();
    finish(&mut gc, &mut graph, &mut store);
    let reference = store.published.unwrap();
    let payload = store.read_page(reference).unwrap();
    let root = gc.committed.root.unwrap().reference;
    let mut missing_root = store.clone();
    missing_root.pages.remove(&root);
    assert!(PagedDurableGc::recover_ref(&mut missing_root, reference, config()).is_err());
    let leaf_ref = store
        .pages
        .iter()
        .find(|(_, bytes)| bytes.starts_with(b"GPL1"))
        .map(|(r, _)| *r)
        .unwrap();
    // Select the current leaf, not an older shared immutable version.
    let mut link = gc.committed.root;
    for level in (0..LEVELS as u8).rev() {
        link = read_index(&mut store, link.unwrap(), level, 0)
            .unwrap()
            .children[0];
    }
    let current_leaf = link.unwrap().reference;
    assert!(store.pages.contains_key(&leaf_ref));
    store.pages.remove(&current_leaf);
    let restored = PagedDurableGc::recover_ref(&mut store, reference, config()).unwrap();
    assert!(restored.contains_live(&mut store, 1).is_err()); // Missing is never false.
    let mut corrupt = payload.clone();
    corrupt[6] ^= 1;
    assert!(PagedDurableGc::recover(&mut store, &corrupt, config()).is_err());
    let mut bad_phase = payload[..payload.len() - 8].to_vec();
    bad_phase[5] = 2;
    assert!(PagedDurableGc::recover(&mut store, &seal(bad_phase), config()).is_err());
    let mut bad_counts = payload[..payload.len() - 8].to_vec();
    bad_counts[70..78].copy_from_slice(&2u64.to_le_bytes()); // Pending > discovered.
    assert!(PagedDurableGc::recover(&mut store, &seal(bad_counts), config()).is_err());
}

#[test]
fn physical_dependency_lookup_keeps_shared_pages_and_drops_old_paths() {
    let mut graph = Graph {
        roots: vec![0, 1 << 48],
        edges: BTreeMap::from([(0, vec![]), (1 << 48, vec![])]),
    };
    let mut gc = new_gc();
    let mut store = MemoryStore::default();
    finish(&mut gc, &mut graph, &mut store);
    let old_manifest = store.published.unwrap();
    let shared_root = gc.committed.root.unwrap().reference;
    let old_leaf = store
        .pages
        .iter()
        .find(|(_, b)| b.starts_with(b"GPL1"))
        .map(|(r, _)| *r)
        .unwrap();
    let mut link = gc.committed.root;
    for level in (0..LEVELS as u8).rev() {
        link = read_index(&mut store, link.unwrap(), level, 0)
            .unwrap()
            .children[0];
    }
    let current_leaf = link.unwrap().reference;
    assert_ne!(old_leaf, current_leaf);
    gc.set_context(b"new bounded runtime cut").unwrap();
    assert!(gc.needs_flush());
    assert!(gc.contains_page_ref(&mut store, old_manifest).is_err());
    assert_eq!(flush(&mut gc, &mut store), 0);
    assert_eq!(gc.committed.root.unwrap().reference, shared_root);
    for (reference, expected) in [
        (old_manifest, false),
        (shared_root, true),
        (old_leaf, false),
        (current_leaf, true),
        (store.published.unwrap(), true),
    ] {
        let before = store.reads;
        assert_eq!(
            gc.contains_page_ref(&mut store, reference).unwrap(),
            expected
        );
        assert!(store.reads - before <= LEVELS + 2);
    }
    let opaque = store.append_page(b"RGI4 runtime-owned root index").unwrap();
    assert!(gc.contains_page_ref(&mut store, opaque).unwrap());
    store.pages.remove(&current_leaf);
    assert!(gc.contains_page_ref(&mut store, old_leaf).is_err());
}

#[test]
fn default_overlay_grows_past_1024_leaves_without_memory_flush() {
    let config = PagedGcConfig::default();
    assert_eq!(config.max_dirty_pages, None);
    let mut gc = PagedDurableGc::new(7, GcView::default(), 0, &[], config).unwrap();
    let mut graph = Graph {
        // Leave roots unfinished so no phase-completion flush is requested.
        roots: (0..1200).map(|i| i * 256).collect(),
        edges: BTreeMap::new(),
    };
    let mut store = MemoryStore::default();
    let read = gc
        .slice(
            &mut graph,
            &mut store,
            SliceBudget {
                edges: 1100,
                bytes: 1100 * 8,
                work: 1100,
            },
        )
        .unwrap();
    assert_eq!(read.edges, 1100);
    let report = gc.report();
    assert_eq!(report.dirty_pages, 1100);
    assert_eq!(report.phase, GcPhase::Roots);
    assert_eq!(report.buffered_work, 1100);
    assert_eq!(report.cache_bound_bytes, None);
    assert_eq!(
        report.dirty_allocated_bytes,
        gc.dirty.capacity() * mem::size_of::<Leaf>()
    );
    assert!(report.dirty_allocated_bytes >= 1100 * mem::size_of::<Leaf>());
    assert!(!gc.needs_flush());
    assert_eq!(store.operations, 0);
    assert!(store.published.is_none());
}

#[test]
fn removing_or_relaxing_memory_limit_does_not_flush_dirty_work() {
    let initial = PagedGcConfig {
        max_dirty_pages: Some(2),
        max_batch_work: 100,
    };
    let mut gc = PagedDurableGc::new(7, GcView::default(), 0, &[], initial).unwrap();
    let mut graph = Graph {
        roots: vec![0, 256, 512, 768],
        edges: BTreeMap::new(),
    };
    let mut store = MemoryStore::default();
    gc.slice(&mut graph, &mut store, budget()).unwrap();
    assert!(gc.needs_flush()); // Explicit two-leaf reservation requires this.
    gc.set_config(PagedGcConfig {
        max_dirty_pages: Some(3),
        ..initial
    })
    .unwrap();
    assert!(!gc.needs_flush());
    gc.slice(&mut graph, &mut store, budget()).unwrap();
    assert_eq!(gc.report().dirty_pages, 2);
    assert!(gc.dirty.capacity() <= 3);
    assert!(gc.needs_flush());
    gc.set_config(PagedGcConfig {
        max_dirty_pages: None,
        ..initial
    })
    .unwrap();
    assert!(!gc.needs_flush());
    gc.slice(&mut graph, &mut store, budget()).unwrap();
    assert_eq!(gc.report().dirty_pages, 3);
    assert_eq!(gc.report().root_cursor, 3);
    assert_eq!(gc.report().cache_bound_bytes, None);
    assert_eq!(store.operations, 0);
}

#[test]
fn tightening_ram_limit_requires_flush_only_when_buffer_must_shrink() {
    let config = PagedGcConfig {
        max_dirty_pages: None,
        max_batch_work: 100,
    };
    let mut gc = PagedDurableGc::new(7, GcView::default(), 0, &[], config).unwrap();
    let mut graph = Graph {
        roots: (0..9).map(|i| i * 256).collect(),
        edges: BTreeMap::new(),
    };
    let mut store = MemoryStore::default();
    gc.slice(
        &mut graph,
        &mut store,
        SliceBudget {
            edges: 5,
            bytes: 40,
            work: 5,
        },
    )
    .unwrap();
    let allocated = gc.dirty.capacity();
    assert!(allocated >= 5);
    // A limit that already accommodates allocation does not disturb dirty work.
    gc.set_config(PagedGcConfig {
        max_dirty_pages: Some(allocated),
        ..config
    })
    .unwrap();
    assert_eq!(gc.report().root_cursor, 5);
    assert!(
        gc.set_config(PagedGcConfig {
            max_dirty_pages: Some(2),
            ..config
        })
        .is_err()
    );
    assert_eq!(gc.report().dirty_pages, 5);
    assert_eq!(gc.config.max_dirty_pages, Some(allocated));
    flush(&mut gc, &mut store);
    gc.set_config(PagedGcConfig {
        max_dirty_pages: Some(2),
        ..config
    })
    .unwrap();
    assert_eq!(gc.dirty.capacity(), 2);
    assert_eq!(
        gc.report().dirty_allocated_bytes,
        2 * mem::size_of::<Leaf>()
    );
    assert_eq!(
        gc.report().cache_bound_bytes,
        Some(PagedGcConfig::fixed_bytes() + 2 * mem::size_of::<Leaf>())
    );
}

#[test]
fn explicit_budgets_have_no_former_ceilings_and_reject_overflow() {
    let bytes = PagedGcConfig::fixed_bytes() + 3000 * mem::size_of::<Leaf>();
    assert!(bytes > 8 * 1024 * 1024);
    let config = PagedGcConfig::from_cache_bytes(bytes, 100).unwrap();
    assert_eq!(config.max_dirty_pages, Some(3000));
    assert!(config.validate().is_ok());
    assert!(PagedGcConfig::from_cache_bytes(usize::MAX, 1).is_err());
    for pages in [0, 1, usize::MAX] {
        assert!(
            PagedGcConfig {
                max_dirty_pages: Some(pages),
                max_batch_work: 1
            }
            .validate()
            .is_err()
        );
    }
    assert!(
        PagedGcConfig {
            max_dirty_pages: None,
            max_batch_work: 0
        }
        .validate()
        .is_err()
    );
}

#[test]
fn unbounded_ram_keeps_work_and_phase_flush_triggers() {
    let mut gc = PagedDurableGc::new(
        7,
        GcView::default(),
        0,
        &[],
        PagedGcConfig {
            max_dirty_pages: None,
            max_batch_work: 2,
        },
    )
    .unwrap();
    let mut graph = Graph {
        roots: vec![0, 256, 512],
        edges: BTreeMap::new(),
    };
    let mut store = MemoryStore::default();
    gc.slice(
        &mut graph,
        &mut store,
        SliceBudget {
            edges: 100,
            bytes: 800,
            work: 100,
        },
    )
    .unwrap();
    assert_eq!(gc.report().root_cursor, 2);
    assert_eq!(gc.report().buffered_work, 2);
    assert!(gc.needs_flush());
    let mut gc =
        PagedDurableGc::new(7, GcView::default(), 0, &[], PagedGcConfig::default()).unwrap();
    let mut graph = Graph::default();
    gc.slice(
        &mut graph,
        &mut store,
        SliceBudget {
            edges: 100,
            bytes: 800,
            work: 100,
        },
    )
    .unwrap();
    assert!(gc.needs_flush());
    assert_eq!(gc.report().phase, GcPhase::Marked);
}

#[test]
fn completed_mark_read_session_reuses_a_leaf_and_keeps_sparse_order() {
    let ids = [0, 1, 128, 255, 256, 10_000, u64::MAX];
    let mut graph = Graph {
        roots: ids.to_vec(),
        edges: ids.into_iter().map(|id| (id, vec![])).collect(),
    };
    let mut store = MemoryStore::default();
    let mut gc = new_gc();
    finish(&mut gc, &mut graph, &mut store);

    let start = store.reads;
    let mut cursor = LiveCursor::default();
    for id in ids {
        assert_eq!(gc.next_live(&mut store, &mut cursor).unwrap(), Some(id));
    }
    let uncached_reads = store.reads - start;

    let start = store.reads;
    let mut cursor = LiveCursor::default();
    {
        let mut marks = gc.completed_mark_reads(&mut store).unwrap();
        for id in ids {
            assert_eq!(marks.next_live(&mut cursor).unwrap(), Some(id));
        }
        assert_eq!(marks.next_live(&mut cursor).unwrap(), None);
    }
    assert!(store.reads - start + 3 * (LEVELS + 1) <= uncached_reads);

    let mut cursor = LiveCursor::default();
    {
        let mut marks = gc.completed_mark_reads(&mut store).unwrap();
        assert!(marks.contains_live(10_000).unwrap());
        assert!(!marks.contains_live(9_999).unwrap());
        assert_eq!(marks.next_live(&mut cursor).unwrap(), Some(0));
        assert!(marks.contains_live(0).unwrap());
        assert!(!marks.contains_live(2).unwrap());
        assert_eq!(marks.next_live(&mut cursor).unwrap(), Some(1));
    }

    let mut cursor = LiveCursor::default();
    let pages = core::mem::take(&mut store.pages);
    assert!(
        gc.completed_mark_reads(&mut store)
            .unwrap()
            .next_live(&mut cursor)
            .is_err()
    );
    store.pages = pages;
    assert_eq!(
        gc.completed_mark_reads(&mut store)
            .unwrap()
            .next_live(&mut cursor)
            .unwrap(),
        Some(0)
    );
}
