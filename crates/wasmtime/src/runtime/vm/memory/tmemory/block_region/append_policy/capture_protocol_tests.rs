use super::*;
use crate::runtime::transaction::TransactionRegionRuntime;
use crate::runtime::transaction::persist::{GcPageReader, shared_allocator_lock_for_storage};

fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let dir = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("capture"), 32).unwrap();
    (dir, region)
}

#[test]
fn capture_inflight_native_guard_rejects_without_partial_exclusion() {
    let (_dir, region) = fixture();
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test().unwrap();
    let mutation = region.native_mutation_guard().unwrap();
    assert!(CaptureBarrier::acquire(&runtime, &permit, &reader).is_err());
    drop(mutation);
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader).unwrap();
    barrier.validate_reader(&reader).unwrap();
}

#[test]
fn capture_raw_mapping_write_resize_and_reformat_refused_before_effects() {
    let (dir, region) = fixture();
    let path = dir.path().join("capture");
    let mut mapping = region.mapping.clone();
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test().unwrap();
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader).unwrap();
    let before = std::fs::read(&path).unwrap();
    {
        let _measurement = io_measurement::begin();
        assert!(mapping.write(0, &before[..8]).is_err());
        assert!(mapping.remap_len(before.len() + BLOCK_SIZE).is_err());
        assert!(FileBackedMapping::new_path(path.clone(), before.len() / 2).is_err());
        let io = io_measurement::snapshot();
        assert_eq!(io.write_attempted_calls, 0);
        assert_eq!(io.flush_attempted_calls, 0);
        assert_eq!(io.fence_data_attempted_calls, 0);
        assert_eq!(io.fence_all_attempted_calls, 0);
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);
    drop(barrier);
    mapping.write(0, &before[..8]).unwrap();
}

#[test]
fn capture_prepared_drop_survives_last_alias_and_reader_drop() {
    let (dir, mut region) = fixture();
    let path = dir.path().join("capture");
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let source = reader
        .with_region_view(0, |view| Ok(view.mapped_region_source().unwrap()))
        .unwrap();
    let old_key = source.storage_coordination_key().unwrap();
    let retained = Arc::downgrade(&source);
    drop(source);
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test().unwrap();
    let mut barrier = CaptureBarrier::acquire(&runtime, &permit, &reader).unwrap();
    let original = region.read(0, 8).unwrap();
    {
        let access = barrier.access(0).unwrap();
        // Same-value physical preparation still requires outcome resolution.
        region.write_for_capture(&access, 0, &original).unwrap();
    }
    drop(barrier);
    drop(reader);
    drop(region);
    let before = std::fs::read(&path).unwrap();
    assert!(FileBackedMemoryBlockRegion::open_for_test(&path).is_err());
    assert!(FileBackedMapping::new_path(path.clone(), before.len()).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let source = retained
        .upgrade()
        .expect("pending preparation dropped actual mapped backing");
    assert_eq!(source.storage_coordination_key().unwrap(), old_key);
    // Even after unlink, the retained open FD prevents this inode identity
    // from being recycled into an unrelated fresh image.
    std::fs::remove_file(&path).unwrap();
    let fresh = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
    assert_ne!(fresh.storage_coordination_key().unwrap(), old_key);
    drop(fresh.native_mutation_guard().unwrap());
}

#[test]
fn capture_same_operation_arc_for_distinct_files_rejected_without_deadlock() {
    let dir = tempfile::tempdir().unwrap();
    let paths = [dir.path().join("a"), dir.path().join("b")];
    let first = FileBackedMemoryBlockRegion::create_for_test(&paths[0], 32).unwrap();
    let second = FileBackedMemoryBlockRegion::create_for_test(&paths[1], 32).unwrap();
    let operation = Arc::new(Mutex::new(()));
    for native in [&first, &second] {
        let actual = shared_allocator_lock_for_storage(
            native.mapping.storage_coordination_key().unwrap(),
            Some(operation.clone()),
        )
        .unwrap();
        assert!(Arc::ptr_eq(&operation, &actual));
    }
    let reader = GcPageReader::from_region_views_for_test(&[first.view(), second.view()]).unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        let runtime = TransactionRegionRuntime::new_for_test();
        let permit = runtime.begin_persistent_gc_for_test().unwrap();
        let result = CaptureBarrier::acquire(&runtime, &permit, &reader);
        send.send(result.err().map(|e| e.to_string())).unwrap();
    });
    let error = recv
        .recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)
        .expect("capture deadlocked on duplicate operation Arc")
        .unwrap();
    assert!(error.contains("operation lock"), "{error}");
    thread.join().unwrap();
    // The failed acquisition must leave neither backing excluded.
    drop(first.native_mutation_guard().unwrap());
    drop(second.native_mutation_guard().unwrap());
}
