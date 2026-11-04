//! Final Keep staging has no liveness authority until its durable publication.
use super::*;
use crate::prelude::*;
use alloc::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
struct Store {
    pages: BTreeMap<GcPageRef, Vec<u8>>,
    durable: BTreeMap<GcPageRef, Vec<u8>>,
    published: Option<GcPageRef>,
    next: u32,
    writes: usize,
    fail_read: bool,
    fail_write: bool,
}
impl Store {
    fn write(&mut self, bytes: &[u8], kind: u32) -> Result<GcPageRef> {
        if self.fail_write {
            crate::bail!("injected Keep write failure");
        }
        self.writes += 1;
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
            sequence: self.next as u64,
            checksum: super::super::checksum(bytes) as u32,
            kind,
        };
        self.pages.insert(reference, bytes.to_vec());
        if kind == 1 {
            self.published = Some(reference);
            self.durable = self.pages.clone();
        }
        Ok(reference)
    }
    fn crash(&mut self) {
        self.pages = self.durable.clone();
        self.fail_read = false;
        self.fail_write = false;
    }
}
impl GcPageStore for Store {
    fn read_page(&mut self, reference: GcPageRef) -> Result<Vec<u8>> {
        if self.fail_read {
            crate::bail!("injected Keep read failure");
        }
        let bytes = self.pages.get(&reference).context("missing Keep page")?;
        ensure!(
            super::super::checksum(bytes) as u32 == reference.checksum,
            "bad Keep page checksum"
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

struct Graph;
impl GcGraph for Graph {
    type Error = &'static str;
    fn root_at(
        &mut self,
        _: GcView,
        cursor: u64,
        _: ReadBudget,
    ) -> core::result::Result<ScanRead, Self::Error> {
        Ok(if cursor == 0 {
            ScanRead::Item {
                target: Some(7),
                next_cursor: 1,
                bytes: 8,
                work: 1,
            }
        } else {
            ScanRead::End { bytes: 0, work: 1 }
        })
    }
    fn edge_at(
        &mut self,
        _: GcView,
        object: u64,
        cursor: u64,
        _: ReadBudget,
    ) -> core::result::Result<ScanRead, Self::Error> {
        Ok(if object == 7 && cursor == 0 {
            ScanRead::Item {
                target: Some(9),
                next_cursor: 1,
                bytes: 8,
                work: 1,
            }
        } else {
            ScanRead::End { bytes: 0, work: 1 }
        })
    }
}
fn config(cap: Option<usize>) -> PagedGcConfig {
    PagedGcConfig {
        max_dirty_pages: cap,
        max_batch_work: 10000,
    }
}
fn fresh(cap: Option<usize>) -> PagedDurableGc {
    PagedDurableGc::new(7, GcView::default(), 0, b"E context", config(cap)).unwrap()
}
fn flush(gc: &mut PagedDurableGc, store: &mut Store) {
    for _ in 0..1000 {
        if gc.flush_step(store, MIN_FLUSH_BYTES).unwrap().done {
            return;
        }
    }
    panic!("Keep flush did not finish");
}
fn completed(cap: Option<usize>) -> (PagedDurableGc, Store) {
    let mut gc = fresh(cap);
    let mut store = Store::default();
    gc.slice(
        &mut Graph,
        &mut store,
        SliceBudget {
            edges: 100,
            bytes: 800,
            work: 100,
        },
    )
    .unwrap();
    assert_eq!(gc.report().phase, GcPhase::Marked);
    flush(&mut gc, &mut store);
    assert!(gc.complete());
    (gc, store)
}
fn recover(store: &mut Store, cap: Option<usize>) -> PagedDurableGc {
    let reference = store.published.unwrap();
    PagedDurableGc::recover_ref(store, reference, config(cap)).unwrap()
}
fn live(gc: &PagedDurableGc, store: &mut Store) -> BTreeSet<u64> {
    let mut ids = BTreeSet::new();
    let mut cursor = LiveCursor::default();
    while let Some(id) = gc.next_live(store, &mut cursor).unwrap() {
        assert!(ids.insert(id));
    }
    ids
}

#[test]
fn final_keep_rejects_incomplete_and_not_yet_published_marked_phase() {
    let mut gc = fresh(None);
    let mut store = Store::default();
    assert!(gc.retain_completed(&mut store, 42).is_err());
    assert!(!gc.report().requires_replay);
    assert_eq!(gc.report().discovered, 0);
    gc.slice(
        &mut Graph,
        &mut store,
        SliceBudget {
            edges: 100,
            bytes: 800,
            work: 100,
        },
    )
    .unwrap();
    assert_eq!(gc.report().phase, GcPhase::Marked);
    assert_eq!(gc.report().pending, 0);
    assert!(gc.retain_completed(&mut store, 42).is_err());
    assert!(!gc.report().requires_replay);
    flush(&mut gc, &mut store);
    assert!(gc.retain_completed(&mut store, 42).unwrap());
}

#[test]
fn final_keep_sparse_union_is_idempotent_and_preserves_e_marks_cursors_and_roots() {
    let (mut gc, mut store) = completed(None);
    let root = gc.entry(&mut store, 7).unwrap();
    let before = gc.report();
    let writes = store.writes;
    let ids = [8, 255, 256, 1u64 << 40, u64::MAX];
    for id in ids {
        assert!(gc.retain_completed(&mut store, id).unwrap());
        assert!(gc.retain_completed(&mut store, id).unwrap());
        let entry = gc.entry(&mut store, id).unwrap();
        assert!(entry.seen());
        assert!(!entry.pending());
        assert_eq!(entry.flags, SEEN | DONE);
        assert_eq!(entry.cursor, 0);
        assert!(!gc.contains_live(&mut store, id).unwrap());
    }
    assert!(gc.retain_completed(&mut store, 7).unwrap());
    let after_root = gc.entry(&mut store, 7).unwrap();
    assert_eq!(
        (after_root.flags, after_root.cursor),
        (root.flags, root.cursor)
    );
    assert_eq!(store.writes, writes);
    assert_eq!(gc.report().discovered, before.discovered + ids.len() as u64);
    assert_eq!(gc.report().root_cursor, before.root_cursor);
    assert_eq!(gc.report().work, before.work);
    assert_eq!(gc.report().pending, 0);
    assert_eq!(gc.next_pending(&mut store).unwrap(), None);
    assert_eq!(live(&gc, &mut store), BTreeSet::from([7, 9]));
    flush(&mut gc, &mut store);
    assert_eq!(
        live(&gc, &mut store),
        BTreeSet::from([7, 8, 9, 255, 256, 1u64 << 40, u64::MAX])
    );
    let gc = recover(&mut store, None);
    assert!(gc.complete());
    assert_eq!(gc.report().pending, 0);
    assert!(gc.contains_live(&mut store, u64::MAX).unwrap());
}

#[test]
fn final_keep_unpublished_overlay_and_staged_pages_are_lost_on_recovery() {
    let (mut gc, mut store) = completed(None);
    let selected = store.published;
    assert!(gc.retain_completed(&mut store, 1u64 << 40).unwrap());
    gc.set_context(b"F context").unwrap();
    let partial = gc.flush_step(&mut store, MIN_FLUSH_BYTES).unwrap();
    assert!(!partial.done);
    assert!(partial.pages_written > 0);
    assert_eq!(store.published, selected);
    assert!(gc.retain_completed(&mut store, 1000).is_err());
    assert!(!gc.report().requires_replay);
    store.crash();
    let gc = recover(&mut store, None);
    assert_eq!(gc.context(), b"E context");
    assert_eq!(live(&gc, &mut store), BTreeSet::from([7, 9]));
}

#[test]
fn final_keep_context_and_union_publish_in_one_final_manifest() {
    let (mut gc, mut store) = completed(None);
    let old = store.published.unwrap();
    assert!(gc.retain_completed(&mut store, 256).unwrap());
    assert!(gc.retain_completed(&mut store, u64::MAX).unwrap());
    gc.set_context(b"closed F context").unwrap();
    let before = PagedDurableGc::recover_ref(&mut store, old, config(None)).unwrap();
    assert_eq!(before.context(), b"E context");
    assert!(!before.contains_live(&mut store, 256).unwrap());
    flush(&mut gc, &mut store);
    let after = recover(&mut store, None);
    assert_eq!(after.context(), b"closed F context");
    assert_eq!(
        live(&after, &mut store),
        BTreeSet::from([7, 9, 256, u64::MAX])
    );
    assert_eq!(after.report().discovered, 4);
    assert_eq!(after.report().pending, 0);
}

#[test]
fn final_keep_explicit_cap_refuses_only_new_leaf_and_retries_after_flush() {
    let (mut gc, mut store) = completed(Some(2));
    assert!(gc.retain_completed(&mut store, 256).unwrap());
    assert!(gc.retain_completed(&mut store, 512).unwrap());
    assert!(gc.retain_completed(&mut store, 257).unwrap());
    assert!(gc.retain_completed(&mut store, 7).unwrap());
    let count = gc.report().discovered;
    assert!(!gc.retain_completed(&mut store, 768).unwrap());
    assert_eq!(gc.report().discovered, count);
    assert_eq!(gc.report().dirty_pages, 2);
    assert!(!gc.report().requires_replay);
    assert!(gc.needs_flush());
    flush(&mut gc, &mut store);
    assert!(gc.retain_completed(&mut store, 768).unwrap());
    flush(&mut gc, &mut store);
    assert_eq!(
        live(&gc, &mut store),
        BTreeSet::from([7, 9, 256, 257, 512, 768])
    );
    assert_eq!(gc.report().pending, 0);
}

#[test]
fn final_keep_storage_errors_require_recovery_without_publishing_union() {
    let (mut gc, mut store) = completed(None);
    let selected = store.published;
    store.fail_read = true;
    assert!(gc.retain_completed(&mut store, 8).is_err());
    assert!(gc.report().requires_replay);
    assert!(gc.retain_completed(&mut store, 8).is_err());
    store.crash();
    let mut gc = recover(&mut store, None);
    assert!(gc.retain_completed(&mut store, 8).unwrap());
    store.fail_write = true;
    assert!(gc.flush_step(&mut store, MIN_FLUSH_BYTES).is_err());
    assert!(gc.report().requires_replay);
    assert_eq!(store.published, selected);
    assert!(gc.retain_completed(&mut store, 256).is_err());
    store.crash();
    let gc = recover(&mut store, None);
    assert_eq!(live(&gc, &mut store), BTreeSet::from([7, 9]));
}
