use super::*;
use crate::runtime::vm::block_region::{BLOCK_SIZE, PersistentGcRegion};

fn latest(log: &TxDurableLog) -> GcManifestCandidate {
    let mut cursor = GcManifestScanCursor::default();
    let mut latest: Option<GcManifestCandidate> = None;
    while !cursor.done {
        let result = log.scan_gc_manifests_step(&mut cursor, 1).unwrap();
        assert!(result.work <= 1);
        for candidate in result.candidates {
            if latest.is_none_or(|old| {
                (old.reference.epoch, old.reference.sequence)
                    < (candidate.reference.epoch, candidate.reference.sequence)
            }) {
                latest = Some(candidate);
            }
        }
    }
    latest.unwrap()
}

#[test]
fn paged_gc_backend_addressed_memory_and_reference_validation() {
    let mut log = TxDurableLog::default();
    let mut store = log.gc_page_store(PAGED_GC_STREAM, 1, 0, 1).unwrap();
    let page = store.append_page(b"page").unwrap();
    assert_eq!(store.read_page(page).unwrap(), b"page");
    let manifest = store.publish(b"PGC1manifest").unwrap();
    assert_eq!(GcPageRef::decode(&page.encode()).unwrap(), page);
    drop(store);
    assert_eq!(latest(&log).reference, manifest);
    let other = TxDurableLog::default();
    assert!(other.read_gc_page_ref(page).is_err());
    for bad in [
        GcPageRef {
            generation: 1,
            ..page
        },
        GcPageRef {
            len: page.len + 1,
            ..page
        },
        GcPageRef {
            sequence: page.sequence + 1,
            ..page
        },
        GcPageRef {
            checksum: page.checksum ^ 1,
            ..page
        },
    ] {
        assert!(log.read_gc_page_ref(bad).is_err());
    }
}

#[test]
fn paged_gc_backend_unpublished_pages_are_not_manifests() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pages");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    let page = log
        .gc_page_store(PAGED_GC_STREAM, 3, 0, 1)
        .unwrap()
        .append_page(b"staged")
        .unwrap();
    let mut cursor = GcManifestScanCursor::default();
    while !cursor.done {
        assert!(
            log.scan_gc_manifests_step(&mut cursor, 2)
                .unwrap()
                .candidates
                .is_empty()
        );
    }
    let mut store = log.gc_page_store(PAGED_GC_STREAM, 3, 1, 2).unwrap();
    let manifest = store.publish(&page.encode()).unwrap();
    drop(store);
    let reader = log.gc_page_reader().unwrap();
    assert_eq!(reader.read_page(page).unwrap(), b"staged");
    drop(log);
    let reopened = TxDurableLog::open_file_backed(&path).unwrap();
    assert_eq!(latest(&reopened).reference, manifest);
    assert_eq!(reopened.read_gc_page_ref(page).unwrap(), b"staged");
}

#[test]
fn paged_gc_backend_torn_page_and_recreated_image_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pages");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    let page = log
        .gc_page_store(PAGED_GC_STREAM, 1, 0, 1)
        .unwrap()
        .append_page(b"page")
        .unwrap();
    log.gc_page_store(PAGED_GC_STREAM, 1, 1, 2)
        .unwrap()
        .publish(b"manifest")
        .unwrap();
    let reader = log.gc_page_reader().unwrap();
    let mut region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    region
        .write(
            page.block as usize * BLOCK_SIZE + page.offset as usize + 40,
            &[255],
        )
        .unwrap();
    region.fence().unwrap();
    assert!(log.read_gc_page_ref(page).is_err());
    assert!(reader.read_page(page).is_err());
    drop(region);
    drop(log);
    let recreated = TxDurableLog::create_file_backed(&path, 64).unwrap();
    assert!(recreated.read_gc_page_ref(page).is_err());
    assert!(reader.read_page(page).is_err());
}

#[test]
fn paged_gc_backend_write_limits_and_exhaustion() {
    let mut log = TxDurableLog::default();
    let mut store = log.gc_page_store(PAGED_GC_STREAM, 1, 0, 1).unwrap();
    assert!(
        store
            .append_page(&vec![0; MAX_GC_PAGE_PAYLOAD_BYTES + 1])
            .is_err()
    );
    let page = store
        .append_page(&vec![7; MAX_GC_PAGE_PAYLOAD_BYTES])
        .unwrap();
    assert_eq!(page.len as usize, MAX_GC_PAGE_BYTES);
    drop(store);
    assert!(
        log.gc_page_store(PAGED_GC_STREAM, 1, u64::MAX, 3)
            .unwrap()
            .publish(b"x")
            .is_err()
    );
    assert!(
        log.gc_page_store(PAGED_GC_STREAM, 1, 2, u32::MAX >> 1)
            .unwrap()
            .publish(b"x")
            .is_err()
    );
    assert!(log.gc_page_store(7, 1, 0, 1).is_err());
}

fn rotate_pgc_stream(path: &Path) {
    // Seal the old stream by installing a new physical tail, without generating
    // thousands of publications merely to fill one 512 KiB log block.
    let mut region = FileBackedMemoryBlockRegion::open_for_test(path).unwrap();
    let block = region.alloc_log_block(PAGED_GC_STREAM, 1).unwrap();
    let chunk = region
        .alloc_data_chunk(0x4000_0000 | PAGED_GC_STREAM, 1, 64 * 1024)
        .unwrap();
    region.flush_log_block(block).unwrap();
    region.flush_data_chunk(chunk).unwrap();
    region.fence().unwrap();
}

#[test]
fn paged_gc_backend_retirement_keeps_shared_pages_then_reclaims_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pages");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    let mut store = log.gc_page_store(PAGED_GC_STREAM, 1, 0, 1).unwrap();
    let shared = store.append_page(b"shared").unwrap();
    let old = store.publish(b"old").unwrap();
    drop(store);
    drop(log);
    rotate_pgc_stream(&path);
    let mut log = TxDurableLog::open_file_backed(&path).unwrap();
    let newest = log
        .gc_page_store(PAGED_GC_STREAM, 2, 0, 3)
        .unwrap()
        .publish(&shared.encode())
        .unwrap();
    let anchor = latest(&log);
    assert_eq!(anchor.reference, newest);
    let mut cursor = GcHistoryRetirementCursor::new(anchor);
    let mut retired_logs = 0;
    while !cursor.done {
        let result = log
            .retire_gc_history_step(&mut cursor, 2, &mut |r| Ok(r == shared))
            .unwrap();
        assert!(result.work <= 2);
        retired_logs += result.retired_log_blocks.len();
    }
    assert_eq!(retired_logs, 1);
    assert_eq!(log.read_gc_page_ref(shared).unwrap(), b"shared");
    // Release the shared dependency with a replacement publication first.
    let replacement = log
        .gc_page_store(PAGED_GC_STREAM, 3, 0, 4)
        .unwrap()
        .publish(b"replacement-without-shared-pages")
        .unwrap();
    let mut cursor = GcHistoryRetirementCursor::new(latest(&log));
    let mut retired_chunks = Vec::new();
    while !cursor.done {
        let result = log
            .retire_gc_history_step(&mut cursor, 1, &mut |_| Ok(false))
            .unwrap();
        assert!(result.work <= 1);
        retired_chunks.extend(result.retired_data_chunks);
    }
    assert!(retired_chunks.contains(&shared.chunk));
    assert!(log.read_gc_page_ref(old).is_err());
    assert!(log.read_gc_page_ref(shared).is_err());
    // The old manifest bytes may remain in the writable tail; they no longer
    // authorize liveness or retention after the replacement is committed.
    assert_eq!(latest(&log).reference, replacement);
    assert_eq!(
        log.read_gc_page_ref(replacement).unwrap(),
        b"replacement-without-shared-pages"
    );
    drop(log);
    let reopened = TxDurableLog::open_file_backed(&path).unwrap();
    assert_eq!(latest(&reopened).reference, replacement);
    let recovered = reopened.recover_region_snapshot().unwrap().unwrap();
    assert_eq!(recovered.gc_manifest, Some(replacement));
    assert!(recovered.gc_records.is_empty());
    assert!(recovered.application_frontier.is_empty());
}

#[test]
fn paged_gc_backend_completed_pgc_survives_physical_history_trim() {
    use crate::runtime::transaction::durable_gc::paged::{
        MIN_FLUSH_BYTES, PagedDurableGc, PagedGcConfig,
    };
    use crate::runtime::transaction::durable_gc::{
        GcGraph, GcView, ReadBudget, ScanRead, SliceBudget,
    };
    struct Graph;
    impl GcGraph for Graph {
        type Error = crate::Error;
        fn root_at(&mut self, _: GcView, cursor: u64, _: ReadBudget) -> Result<ScanRead> {
            Ok(if cursor == 0 {
                ScanRead::Item {
                    target: Some(1),
                    next_cursor: 1,
                    bytes: 8,
                    work: 1,
                }
            } else {
                ScanRead::End { bytes: 0, work: 1 }
            })
        }
        fn edge_at(&mut self, _: GcView, _: u64, _: u64, _: ReadBudget) -> Result<ScanRead> {
            Ok(ScanRead::End { bytes: 0, work: 1 })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gc");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    let config = PagedGcConfig {
        max_dirty_pages: Some(2),
        max_batch_work: 2,
    };
    let mut gc = PagedDurableGc::new(
        1,
        GcView {
            generation: 1,
            publication_cut: 1,
            birth_frontier: 2,
        },
        0,
        b"",
        config,
    )
    .unwrap();
    let mut store = log.gc_page_store(PAGED_GC_STREAM, 1, 0, 1).unwrap();
    while !gc.complete() {
        gc.slice(
            &mut Graph,
            &mut store,
            SliceBudget {
                bytes: 64,
                edges: 2,
                work: 2,
            },
        )
        .unwrap();
        while gc.needs_flush() {
            gc.flush_step(&mut store, MIN_FLUSH_BYTES).unwrap();
        }
    }
    let old = gc.manifest_ref().unwrap();
    let sequence = store.next_sequence();
    let txid = store.next_txid();
    drop(store);
    drop(log);
    rotate_pgc_stream(&path);
    let mut log = TxDurableLog::open_file_backed(&path).unwrap();
    let mut store = log
        .gc_page_store(PAGED_GC_STREAM, 1, sequence, txid)
        .unwrap();
    // A context-only publication shares every immutable mark/index page.
    gc.set_context(b"updated-provenance").unwrap();
    while gc.needs_flush() {
        gc.flush_step(&mut store, MIN_FLUSH_BYTES).unwrap();
    }
    drop(store);
    let current = gc.manifest_ref().unwrap();
    assert_ne!(old, current);
    let mut reader = log.gc_page_reader().unwrap();
    let mut cursor = GcHistoryRetirementCursor::new(latest(&log));
    let mut retired = 0;
    while !cursor.done {
        let report = log
            .retire_gc_history_step(&mut cursor, 1, &mut |reference| {
                gc.contains_page_ref(&mut reader, reference)
            })
            .unwrap();
        retired += report.retired_log_blocks.len();
    }
    assert_eq!(retired, 1);
    assert!(gc.contains_live(&mut reader, 1).unwrap());
    drop(reader);
    drop(log);
    let log = TxDurableLog::open_file_backed(&path).unwrap();
    let selected = log
        .recover_region_snapshot()
        .unwrap()
        .unwrap()
        .gc_manifest
        .unwrap();
    assert_eq!(selected, current);
    let mut reader = log.gc_page_reader().unwrap();
    let recovered = PagedDurableGc::recover_ref(&mut reader, selected, config).unwrap();
    assert!(recovered.complete());
    assert!(recovered.contains_live(&mut reader, 1).unwrap());
    assert_eq!(recovered.context(), b"updated-provenance");
}

#[test]
fn paged_gc_backend_generation_checks_refuse_current_tail_retirement() {
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("gc"), 64).unwrap();
    let stream = region.stream_cursor(PAGED_GC_STREAM);
    let record = RecoveredGcRecord {
        stream_id: PAGED_GC_STREAM,
        txid: 1,
        epoch: 1,
        sequence: 0,
        payload: b"GCP1page".to_vec(),
    }
    .encode()
    .unwrap();
    let location = region.append_data_record(stream, &record).unwrap();
    let generation = region.block_generation(location.data_block).unwrap();
    assert!(
        !PersistentGcRegion::gc_retire_generation(
            &mut region,
            location.chunk_start_block,
            generation,
            false
        )
        .unwrap()
    );
    assert!(
        !PersistentGcRegion::gc_retire_generation(
            &mut region,
            location.chunk_start_block,
            generation + 1,
            false
        )
        .unwrap()
    );
}
