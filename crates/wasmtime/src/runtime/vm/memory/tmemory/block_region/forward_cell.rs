//! Low-level cache-cell storage tests; record/source admission belongs to callers.

use super::*;

#[test]
fn unsupported_source_refuses_forward_cell_stores() {
    let source = SyntheticRecoveredWinnerSource::default();
    let source: &dyn MappedRegionSource = &source;
    let error = source.store_rebuildable_forward_cell(0, 1).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("does not support rebuildable forward cell stores")
    );
    let owner = Arc::new(StorageExecutionOwner::new());
    assert!(
        !source
            .try_replace_rebuildable_forward_cell_with_owner(0, 1, 2, &owner)
            .unwrap()
    );
    assert!(
        source
            .store_rebuildable_forward_cell_with_owner(0, 1, &owner)
            .unwrap_err()
            .to_string()
            .contains("does not support owned rebuildable forward cell stores")
    );
}

#[cfg(unix)]
#[test]
fn conditional_forward_cell_is_eight_aligned_and_only_writes_on_change() -> Result<()> {
    let mut mapping = FileBackedMapping::new_temp(4096)?;
    mapping.write(0, &[0xa5; 24])?;
    let source = mapping.metadata_clone();
    let owner = Arc::new(StorageExecutionOwner::new());
    owner.claim(vec![source.backing_lifetime_pin()?])?;
    let before = 0x0123_4567_89ab_cdef;
    let after = 0xfedc_ba98_7654_3210;
    source.store_rebuildable_forward_cell_with_owner(8, before, &owner)?;
    let _measurement = io_measurement::begin();
    for (expected, replacement) in [(0, after), (before, 0), (before, before), (after, before)] {
        assert!(!source.try_replace_rebuildable_forward_cell_with_owner(
            8,
            expected,
            replacement,
            &owner
        )?);
        assert_eq!(mapping.read(8, 8)?, before.to_le_bytes());
    }
    assert!(source.try_replace_rebuildable_forward_cell_with_owner(8, before, after, &owner)?);
    assert!(!source.try_replace_rebuildable_forward_cell_with_owner(8, before, after, &owner)?);
    assert_eq!(mapping.read(8, 8)?, after.to_le_bytes());
    assert_eq!(mapping.read(0, 8)?, [0xa5; 8]);
    assert_eq!(mapping.read(16, 8)?, [0xa5; 8]);
    let counters = io_measurement::snapshot();
    assert_eq!(counters.write_successful_calls, 1);
    assert_eq!(counters.write_successful_bytes, 8);
    assert_eq!(counters.flush_attempted_calls, 0);
    assert_eq!(counters.fence_data_attempted_calls, 0);
    assert_eq!(counters.fence_all_attempted_calls, 0);
    Ok(())
}

#[cfg(unix)]
#[test]
fn conditional_forward_cell_checks_owner_and_bounds_without_writing() -> Result<()> {
    let mapping = FileBackedMapping::new_temp(4096)?;
    let source = mapping.metadata_clone();
    let owner = Arc::new(StorageExecutionOwner::new());
    owner.claim(vec![source.backing_lifetime_pin()?])?;
    source.store_rebuildable_forward_cell_with_owner(4088, 1, &owner)?;
    let before = mapping.read(0, 4096)?;
    let foreign = Arc::new(StorageExecutionOwner::new());
    assert!(
        source
            .try_replace_rebuildable_forward_cell_with_owner(4088, 1, 2, &foreign)
            .is_err()
    );
    for offset in [4089, 4092, 4096, usize::MAX - 7, usize::MAX] {
        assert!(
            source
                .try_replace_rebuildable_forward_cell_with_owner(offset, 1, 2, &owner)
                .is_err()
        );
    }
    assert_eq!(mapping.read(0, 4096)?, before);
    Ok(())
}

#[cfg(unix)]
#[test]
fn conditional_hint_racing_append_cannot_replace_a_null_tail() -> Result<()> {
    use std::sync::Barrier;
    let mapping = FileBackedMapping::new_temp(4096)?;
    let owner = Arc::new(StorageExecutionOwner::new());
    owner.claim(vec![mapping.backing_lifetime_pin()?])?;
    // A's observed successor is B; C is the tail observed by the shortener.
    // Appending D changes C's cell, independently of shortening A to C.
    mapping.store_rebuildable_forward_cell_with_owner(8, 2, &owner)?;
    let barrier = Arc::new(Barrier::new(2));
    let source = mapping.metadata_clone();
    let append_owner = owner.clone();
    let append_barrier = barrier.clone();
    let append = std::thread::spawn(move || -> Result<()> {
        append_barrier.wait();
        source.store_rebuildable_forward_cell_with_owner(24, 4, &append_owner)
    });
    barrier.wait();
    assert!(mapping.try_replace_rebuildable_forward_cell_with_owner(8, 2, 3, &owner)?);
    // Neither before nor after the append may a hint claim a null cell.
    assert!(!mapping.try_replace_rebuildable_forward_cell_with_owner(24, 0, 3, &owner)?);
    append.join().unwrap()?;
    assert!(!mapping.try_replace_rebuildable_forward_cell_with_owner(24, 0, 3, &owner)?);
    assert_eq!(mapping.read(8, 8)?, 3u64.to_le_bytes());
    assert_eq!(mapping.read(24, 8)?, 4u64.to_le_bytes());
    Ok(())
}

#[cfg(unix)]
#[test]
fn conditional_forward_cells_share_exclusion_across_independent_hard_link_opens() -> Result<()> {
    use std::sync::Barrier;
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("cells");
    let alias = directory.path().join("alias");
    let mapping = FileBackedMapping::new_path(path.clone(), 4096)?;
    std::fs::hard_link(&path, &alias)?;
    let independent = FileBackedMapping::open_existing_path(alias)?;
    let owner = Arc::new(StorageExecutionOwner::new());
    owner.claim(vec![mapping.backing_lifetime_pin()?])?;
    mapping.store_rebuildable_forward_cell_with_owner(8, 1, &owner)?;
    let barrier = Arc::new(Barrier::new(3));
    let mut workers = Vec::new();
    for (source, replacement) in [(mapping.metadata_clone(), 2), (independent, 3)] {
        let barrier = barrier.clone();
        let owner = owner.clone();
        workers.push(std::thread::spawn(move || {
            barrier.wait();
            source.try_replace_rebuildable_forward_cell_with_owner(8, 1, replacement, &owner)
        }));
    }
    barrier.wait();
    let mut winners = 0;
    for worker in workers {
        winners += usize::from(worker.join().unwrap()?);
    }
    assert_eq!(winners, 1);
    let value = u64::from_le_bytes(mapping.read(8, 8)?.try_into().unwrap());
    assert!(matches!(value, 2 | 3));
    Ok(())
}

#[cfg(unix)]
#[test]
fn conditional_forward_cell_waits_for_independent_mapped_borrow() -> Result<()> {
    use std::sync::mpsc::{self, TryRecvError};
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("cell-borrow");
    let mapping = FileBackedMapping::new_path(path.clone(), 4096)?;
    let independent = FileBackedMapping::open_existing_path(path)?;
    let owner = Arc::new(StorageExecutionOwner::new());
    owner.claim(vec![mapping.backing_lifetime_pin()?])?;
    mapping.store_rebuildable_forward_cell_with_owner(8, 1, &owner)?;
    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let mut worker = None;
    independent.with_mapped_slice(8, 8, &mut |bytes| {
        let source = mapping.metadata_clone();
        let owner = owner.clone();
        let started_tx = started_tx.clone();
        let finished_tx = finished_tx.clone();
        worker = Some(std::thread::spawn(move || -> Result<()> {
            started_tx.send(())?;
            let changed =
                source.try_replace_rebuildable_forward_cell_with_owner(8, 1, 2, &owner)?;
            finished_tx.send(changed)?;
            Ok(())
        }));
        started_rx.recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)?;
        assert_eq!(finished_rx.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(bytes, &1u64.to_le_bytes());
        Ok(())
    })?;
    assert!(finished_rx.recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)?);
    worker.unwrap().join().unwrap()?;
    assert_eq!(mapping.read(8, 8)?, 2u64.to_le_bytes());
    Ok(())
}

#[cfg(unix)]
#[test]
fn conditional_forward_cell_propagates_byte_lock_poison() -> Result<()> {
    let mapping = FileBackedMapping::new_temp(4096)?;
    let owner = Arc::new(StorageExecutionOwner::new());
    owner.claim(vec![mapping.backing_lifetime_pin()?])?;
    let native = mapping.inner.native_exclusion.clone();
    let _ = std::thread::spawn(move || {
        let _guard = native.mapping_bytes().write().unwrap();
        panic!("poison mapped byte access");
    })
    .join();
    let error = mapping
        .try_replace_rebuildable_forward_cell_with_owner(8, 1, 2, &owner)
        .unwrap_err();
    assert!(error.to_string().contains("byte-access lock poisoned"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn metadata_source_cell_write_requires_explicit_matching_execution_owner() -> Result<()> {
    let mapping = FileBackedMapping::new_temp(4096)?;
    let source = mapping.metadata_clone();
    let owner = Arc::new(StorageExecutionOwner::new());
    owner.claim(vec![source.backing_lifetime_pin()?])?;
    assert!(source.requested_execution_owner()?.is_none());
    assert!(
        source
            .store_rebuildable_forward_cell(8, 1)
            .unwrap_err()
            .to_string()
            .contains("storage belongs to another execution runtime")
    );
    let foreign = Arc::new(StorageExecutionOwner::new());
    assert!(
        source
            .store_rebuildable_forward_cell_with_owner(8, 1, &foreign)
            .is_err()
    );
    assert_eq!(mapping.read(8, 8)?, [0; 8]);

    let _measurement = io_measurement::begin();
    let value = 0x0123_4567_89ab_cdef_u64;
    source.store_rebuildable_forward_cell_with_owner(8, value, &owner)?;
    assert_eq!(mapping.read(8, 8)?, value.to_le_bytes());
    let counters = io_measurement::snapshot();
    assert_eq!(counters.write_successful_calls, 1);
    assert_eq!(counters.write_successful_bytes, 8);
    assert_eq!(counters.flush_attempted_calls, 0);
    assert_eq!(counters.fence_data_attempted_calls, 0);
    assert_eq!(counters.fence_all_attempted_calls, 0);
    Ok(())
}

#[cfg(unix)]
#[test]
fn file_forward_cell_roundtrip_is_eight_aligned_and_does_not_flush() -> Result<()> {
    let mut mapping = FileBackedMapping::new_temp(4096)?;
    mapping.write(0, &[0xa5; 24])?;
    let source: Arc<dyn MappedRegionSource> = Arc::new(mapping.metadata_clone());
    let pin = source.backing_lifetime_pin()?;
    pin.validate_key()?;
    assert_eq!(
        source.storage_coordination_key_for_range(8, 8)?,
        Some((pin.key().clone(), 8))
    );

    let _measurement = io_measurement::begin();
    for value in [0x0123_4567_89ab_cdef_u64, u64::MAX, 0] {
        source.store_rebuildable_forward_cell(8, value)?;
        source.with_mapped_slice(8, 8, &mut |bytes| {
            assert_eq!(bytes, &value.to_le_bytes());
            Ok(())
        })?;
        assert_eq!(mapping.read(8, 8)?, value.to_le_bytes());
        assert_eq!(mapping.read(0, 8)?, [0xa5; 8]);
        assert_eq!(mapping.read(16, 8)?, [0xa5; 8]);
    }
    let counters = io_measurement::snapshot();
    assert_eq!(counters.write_attempted_calls, 3);
    assert_eq!(counters.write_successful_calls, 3);
    assert_eq!(counters.write_successful_bytes, 24);
    assert_eq!(counters.flush_attempted_calls, 0);
    assert_eq!(counters.fence_data_attempted_calls, 0);
    assert_eq!(counters.fence_all_attempted_calls, 0);
    Ok(())
}

#[cfg(unix)]
#[test]
fn file_forward_cell_rejects_overflow_and_out_of_bounds_without_writing() -> Result<()> {
    let mapping = FileBackedMapping::new_temp(4096)?;
    let source: &dyn MappedRegionSource = &mapping;
    let value = 0xfedc_ba98_7654_3210_u64;
    source.store_rebuildable_forward_cell(4088, value)?;
    let before = mapping.read(0, 4096)?;

    for offset in [4089, 4092, 4096, usize::MAX - 7, usize::MAX] {
        let error = source
            .store_rebuildable_forward_cell(offset, 0)
            .unwrap_err();
        let expected = if offset.checked_add(8).is_none() {
            "range overflow"
        } else {
            "range out of bounds"
        };
        assert!(error.to_string().contains(expected));
        assert_eq!(mapping.read(0, 4096)?, before);
    }
    assert_eq!(mapping.read(4088, 8)?, value.to_le_bytes());
    Ok(())
}

#[cfg(unix)]
#[test]
fn file_forward_cell_store_waits_for_mapped_slice_callback() -> Result<()> {
    use std::sync::mpsc::{self, TryRecvError};

    let mapping = FileBackedMapping::new_temp(4096)?;
    let before = 0x1111_2222_3333_4444_u64;
    let after = 0xaaaa_bbbb_cccc_dddd_u64;
    mapping.store_rebuildable_forward_cell(8, before)?;
    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let mut worker = None;
    mapping.with_mapped_slice(8, 8, &mut |bytes| {
        assert_eq!(bytes, &before.to_le_bytes());
        let source = mapping.metadata_clone();
        // FnMut callbacks cannot move these senders out of their environment.
        let started_tx = started_tx.clone();
        let finished_tx = finished_tx.clone();
        worker = Some(std::thread::spawn(move || -> Result<()> {
            started_tx.send(())?;
            source.store_rebuildable_forward_cell(8, after)?;
            finished_tx.send(())?;
            Ok(())
        }));
        started_rx.recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)?;
        assert_eq!(finished_rx.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(bytes, &before.to_le_bytes());
        Ok(())
    })?;
    finished_rx.recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)?;
    worker.unwrap().join().unwrap()?;
    assert_eq!(mapping.read(8, 8)?, after.to_le_bytes());
    Ok(())
}

#[cfg(unix)]
#[test]
fn dax_region_forward_cell_source_uses_shared_file_mapping() -> Result<()> {
    let mut region = DaxPmemBlockRegion::new_for_test(2)?;
    let offset = region.alloc_chunk(1)?.byte_range().start + 8;
    let source = region.view().mapped_region_source().unwrap();
    let value = 0x0123_4567_89ab_cdef_u64;
    source.store_rebuildable_forward_cell(offset, value)?;
    assert_eq!(region.read(offset, 8)?, value.to_le_bytes());
    assert!(
        source
            .store_rebuildable_forward_cell(region.bytes_len(), value)
            .is_err()
    );
    Ok(())
}
