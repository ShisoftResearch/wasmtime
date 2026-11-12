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
        source
            .store_rebuildable_forward_cell_with_owner(0, 1, &owner)
            .unwrap_err()
            .to_string()
            .contains("does not support owned rebuildable forward cell stores")
    );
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
            .store_rebuildable_forward_cell(4, 1)
            .unwrap_err()
            .to_string()
            .contains("storage belongs to another execution runtime")
    );
    let foreign = Arc::new(StorageExecutionOwner::new());
    assert!(
        source
            .store_rebuildable_forward_cell_with_owner(4, 1, &foreign)
            .is_err()
    );
    assert_eq!(mapping.read(4, 8)?, [0; 8]);

    let _measurement = io_measurement::begin();
    let value = 0x0123_4567_89ab_cdef_u64;
    source.store_rebuildable_forward_cell_with_owner(4, value, &owner)?;
    assert_eq!(mapping.read(4, 8)?, value.to_le_bytes());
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
fn file_forward_cell_roundtrip_is_four_aligned_and_does_not_flush() -> Result<()> {
    let mut mapping = FileBackedMapping::new_temp(4096)?;
    mapping.write(0, &[0xa5; 16])?;
    let source: Arc<dyn MappedRegionSource> = Arc::new(mapping.metadata_clone());
    let pin = source.backing_lifetime_pin()?;
    pin.validate_key()?;
    assert_eq!(
        source.storage_coordination_key_for_range(4, 8)?,
        Some((pin.key().clone(), 4))
    );

    let _measurement = io_measurement::begin();
    for value in [0x0123_4567_89ab_cdef_u64, u64::MAX, 0] {
        source.store_rebuildable_forward_cell(4, value)?;
        source.with_mapped_slice(4, 8, &mut |bytes| {
            assert_eq!(bytes, &value.to_le_bytes());
            Ok(())
        })?;
        assert_eq!(mapping.read(4, 8)?, value.to_le_bytes());
        assert_eq!(mapping.read(0, 4)?, [0xa5; 4]);
        assert_eq!(mapping.read(12, 4)?, [0xa5; 4]);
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
    use std::time::Duration;

    let mapping = FileBackedMapping::new_temp(4096)?;
    let before = 0x1111_2222_3333_4444_u64;
    let after = 0xaaaa_bbbb_cccc_dddd_u64;
    mapping.store_rebuildable_forward_cell(4, before)?;
    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let mut worker = None;
    mapping.with_mapped_slice(4, 8, &mut |bytes| {
        assert_eq!(bytes, &before.to_le_bytes());
        let source = mapping.metadata_clone();
        // FnMut callbacks cannot move these senders out of their environment.
        let started_tx = started_tx.clone();
        let finished_tx = finished_tx.clone();
        worker = Some(std::thread::spawn(move || -> Result<()> {
            started_tx.send(())?;
            source.store_rebuildable_forward_cell(4, after)?;
            finished_tx.send(())?;
            Ok(())
        }));
        started_rx.recv_timeout(Duration::from_secs(5))?;
        assert_eq!(finished_rx.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(bytes, &before.to_le_bytes());
        Ok(())
    })?;
    finished_rx.recv_timeout(Duration::from_secs(5))?;
    worker.unwrap().join().unwrap()?;
    assert_eq!(mapping.read(4, 8)?, after.to_le_bytes());
    Ok(())
}

#[cfg(unix)]
#[test]
fn dax_region_forward_cell_source_uses_shared_file_mapping() -> Result<()> {
    let mut region = DaxPmemBlockRegion::new_for_test(2)?;
    let offset = region.alloc_chunk(1)?.byte_range().start + 4;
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
