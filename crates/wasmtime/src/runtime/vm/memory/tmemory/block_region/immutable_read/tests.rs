//! Native fixtures own their backings exclusively: no runtime can retire,
//! truncate, reuse or mutate them during a decoder callback. This supplies the
//! payload/lifetime preconditions independently of a live transaction runtime.
use super::super::{DaxPmemMapping, DurableMappedBytes, MappedRegionSource};
use super::*;

const VALUE: u32 = 0x1234_5678;
const PAYLOAD: usize = 3; // Intentionally unaligned: decoding must be bytewise.

fn fixture() -> Result<FileBackedMapping> {
    let mut mapping = FileBackedMapping::new_temp(4096)?;
    mapping.write(PAYLOAD, &VALUE.to_le_bytes())?;
    Ok(mapping)
}

fn value(range: &ImmutableMappedRange) -> Result<u32> {
    // SAFETY: tests own these exact initialized bytes exclusively; no callback
    // writes/reenters, and the backing is never truncated or reused.
    unsafe {
        range.borrow().with_range(0, 4, |bytes| {
            Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
        })
    }
}

#[test]
fn immutable_payload_native_pin_is_send_sync_and_independent() -> Result<()> {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<ImmutableMappedRange>();
    send_sync::<StableReadRange<'static>>();

    let mapping = fixture()?;
    let source: &dyn MappedRegionSource = &mapping;
    let range = source.pin_immutable_range(PAYLOAD, 4)?.unwrap();
    assert_eq!(range.source_offset(), PAYLOAD);
    assert_eq!(range.len(), 4);
    assert_eq!(range.backing_key(), &mapping.storage_coordination_key()?);
    assert_ne!(
        range.mapping.pointer.as_ptr(),
        mapping
            .inner
            .memory
            .read()
            .as_non_null()
            .cast::<u8>()
            .as_ptr(),
    );
    assert_eq!(value(&range)?, VALUE);

    let mut observed = None;
    // SAFETY: the fixture is immutable and exclusively owned during decoding.
    unsafe {
        range.with_mapped_slice(0, 4, &mut |bytes| {
            observed = Some(u32::from_le_bytes(bytes.try_into().unwrap()));
            Ok(())
        })?;
    }
    assert_eq!(observed, Some(VALUE));
    Ok(())
}

#[test]
fn immutable_payload_cache_reuses_prefix_and_pins_old_generation_on_growth() -> Result<()> {
    let mut mapping = fixture()?;
    let old = mapping.pin_immutable_range(PAYLOAD, 4)?.unwrap();
    let old_pointer = old.mapping.pointer.as_ptr();
    let second = mapping
        .metadata_clone()
        .pin_immutable_range(PAYLOAD, 4)?
        .unwrap();
    assert!(Arc::ptr_eq(&old.mapping, &second.mapping));

    mapping.remap_len(8192)?;
    mapping.write(6000, &VALUE.to_le_bytes())?;
    let grown = mapping.pin_immutable_range(6000, 4)?.unwrap();
    assert!(!Arc::ptr_eq(&old.mapping, &grown.mapping));
    assert_eq!(old.mapping.pointer.as_ptr(), old_pointer);
    assert_eq!(old.mapping.len, 4096);
    assert_eq!(grown.mapping.len, 8192);
    assert_eq!(value(&old)?, VALUE);
    assert_eq!(value(&grown)?, VALUE);
    assert!(mapping.pin_immutable_range(8192, 1).is_err());
    Ok(())
}

#[test]
fn immutable_payload_warm_decode_does_not_lock_or_clone_arc() -> Result<()> {
    let mapping = fixture()?;
    let range = mapping.pin_immutable_range(PAYLOAD, 4)?.unwrap();
    let count = Arc::strong_count(&range.mapping);
    // Neither lock guards payload bytes; holding them without mutating anything
    // must not block the independently owned payload mapping's warm decoder.
    let _cache = mapping.inner.immutable_read.lock().unwrap();
    let _writer_pointer = mapping.inner.memory.write();
    for _ in 0..32 {
        assert_eq!(value(&range)?, VALUE);
    }
    assert_eq!(Arc::strong_count(&range.mapping), count);
    Ok(())
}

#[test]
fn immutable_payload_pin_outlives_writer_unlink_and_crosses_threads() -> Result<()> {
    let mapping = fixture()?;
    let path = mapping.path().to_path_buf();
    let range = mapping.pin_immutable_range(PAYLOAD, 4)?.unwrap();
    let weak = Arc::downgrade(&range.mapping);
    drop(mapping);
    assert!(!path.exists());
    assert!(weak.upgrade().is_some());
    let actual = std::thread::spawn(move || value(&range)).join().unwrap()?;
    assert_eq!(actual, VALUE);
    assert!(weak.upgrade().is_none());
    Ok(())
}

#[test]
fn immutable_payload_bounds_are_pin_relative_and_checked_before_callback() -> Result<()> {
    let mapping = fixture()?;
    assert!(mapping.pin_immutable_range(4095, 2).is_err());
    assert!(mapping.pin_immutable_range(usize::MAX, 2).is_err());
    assert!(mapping.pin_immutable_range(4097, 0).is_err());
    let range = mapping.pin_immutable_range(PAYLOAD, 4)?.unwrap();
    let called = core::cell::Cell::new(false);
    for (offset, len) in [(4, 1), (usize::MAX, 2), (5, 0)] {
        // SAFETY: invalid subranges fail before any borrow/callback is created.
        let result = unsafe {
            range.with_range(offset, len, |_| {
                called.set(true);
                Ok(())
            })
        };
        assert!(result.is_err());
    }
    assert!(!called.get());
    // SAFETY: empty subrange at the end of this still-live immutable payload.
    unsafe {
        range.with_range(4, 0, |bytes| {
            assert!(bytes.is_empty());
            Ok(())
        })
    }?;
    Ok(())
}

#[test]
fn immutable_payload_empty_prefix_is_supported_without_mmap() -> Result<()> {
    let mapping = FileBackedMapping::new_temp(0)?;
    let range = mapping.pin_immutable_range(0, 0)?.unwrap();
    assert_eq!(range.len(), 0);
    // SAFETY: zero-byte decoding on the exclusively owned empty backing.
    unsafe { range.with_range(0, 0, |bytes| Ok(assert!(bytes.is_empty()))) }?;
    assert!(mapping.pin_immutable_range(0, 1).is_err());
    Ok(())
}

#[derive(Debug)]
struct UnsupportedSource;

impl MappedRegionSource for UnsupportedSource {
    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        decode: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        ensure!(offset == 0 && len == 4, "unsupported-source test range");
        decode(&VALUE.to_le_bytes())
    }
}

#[test]
fn immutable_payload_unsupported_source_retains_existing_read_fallback() -> Result<()> {
    let source: &dyn MappedRegionSource = &UnsupportedSource;
    assert!(source.pin_immutable_range(0, 4)?.is_none());
    let mut actual = None;
    source.with_mapped_slice(0, 4, &mut |bytes| {
        actual = Some(u32::from_le_bytes(bytes.try_into().unwrap()));
        Ok(())
    })?;
    assert_eq!(actual, Some(VALUE));
    Ok(())
}

#[test]
fn immutable_payload_research_dax_source_delegates_to_file_pin() -> Result<()> {
    let mut mapping = DaxPmemMapping::new_research_temp_with_execution_owner(4096, None)?;
    mapping.mapping.write(PAYLOAD, &VALUE.to_le_bytes())?;
    // DAX regions expose a metadata-only FileBackedMapping source, including
    // real fsdax. This fixture checks delegation, not hardware PMEM behavior.
    let source: Arc<dyn MappedRegionSource> = Arc::new(mapping.mapping.metadata_clone());
    let range = source.pin_immutable_range(PAYLOAD, 4)?.unwrap();
    mapping.remap_len(8192)?;
    drop(source);
    drop(mapping);
    assert_eq!(value(&range)?, VALUE);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn immutable_payload_pin_survives_whole_prefix_fixed_remap() -> Result<()> {
    use super::super::MappedAddressWindow;
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("fixed");
    let reserved_len = 4 * rustix::param::page_size();
    let mut fixed = None;
    for _ in 0..32 {
        // SAFETY: temporary anonymous reservation solely to locate a candidate.
        // The real constructor uses NOREPLACE and rejects a subsequent collision.
        let address = unsafe {
            rustix::mm::mmap_anonymous(
                core::ptr::null_mut(),
                reserved_len,
                rustix::mm::ProtFlags::empty(),
                rustix::mm::MapFlags::PRIVATE,
            )?
        };
        unsafe {
            rustix::mm::munmap(address, reserved_len)?;
        }
        let base = address as usize;
        match FileBackedMapping::new_path_in_window(
            path.clone(),
            rustix::param::page_size(),
            MappedAddressWindow { base, reserved_len },
        ) {
            Ok(mapping) => {
                fixed = Some((mapping, base));
                break;
            }
            Err(error) => {
                let rendered = format!("{error:?}");
                if !rendered.contains("File exists") {
                    return Err(error);
                }
            }
        }
    }
    let (mut mapping, base) = fixed.context("fixed test window repeatedly collided")?;
    mapping.write(PAYLOAD, &VALUE.to_le_bytes())?;
    let range = mapping.pin_immutable_range(PAYLOAD, 4)?.unwrap();
    assert_ne!(range.mapping.pointer.as_ptr() as usize, base);
    mapping.remap_len(2 * rustix::param::page_size())?;
    assert_eq!(
        mapping
            .inner
            .memory
            .read()
            .as_non_null()
            .cast::<u8>()
            .as_ptr() as usize,
        base
    );
    assert_eq!(value(&range)?, VALUE);
    drop(mapping);
    assert_eq!(value(&range)?, VALUE);
    Ok(())
}

#[cfg(feature = "transaction-address-offset")]
mod offset {
    use super::*;

    #[test]
    fn atomic_forward_cell_rejects_unaligned_and_uses_append_and_shortening_cas() -> Result<()> {
        use super::super::super::StorageExecutionOwner;
        let mapping = fixture()?;
        let source = mapping.metadata_clone();
        let owner = Arc::new(StorageExecutionOwner::new());
        owner.claim(vec![source.backing_lifetime_pin()?])?;
        assert_eq!(source.load_rebuildable_forward_cell(64)?, 0);
        for offset in [4, 12, 60, 68] {
            assert!(source.load_rebuildable_forward_cell(offset).is_err());
            assert!(
                source
                    .store_rebuildable_forward_cell_with_owner(offset, 2, &owner)
                    .is_err()
            );
            assert!(
                source
                    .compare_exchange_rebuildable_forward_cell_with_owner(offset, 0, 2, &owner)
                    .is_err()
            );
            assert!(
                source
                    .try_replace_rebuildable_forward_cell_with_owner(offset, 1, 2, &owner)
                    .is_err()
            );
        }
        assert!(!source.try_replace_rebuildable_forward_cell_with_owner(64, 0, 2, &owner)?);
        assert_eq!(source.load_rebuildable_forward_cell(64)?, 0);
        assert!(source.compare_exchange_rebuildable_forward_cell_with_owner(64, 0, 2, &owner)?);
        assert!(!source.compare_exchange_rebuildable_forward_cell_with_owner(64, 0, 3, &owner)?);
        assert!(source.try_replace_rebuildable_forward_cell_with_owner(64, 2, 4, &owner)?);
        assert!(!source.try_replace_rebuildable_forward_cell_with_owner(64, 2, 6, &owner)?);
        for (expected, replacement) in [(4, 0), (4, 4)] {
            assert!(
                source
                    .compare_exchange_rebuildable_forward_cell_with_owner(
                        64,
                        expected,
                        replacement,
                        &owner
                    )
                    .is_err()
            );
        }
        let foreign = Arc::new(StorageExecutionOwner::new());
        assert!(
            source
                .compare_exchange_rebuildable_forward_cell_with_owner(64, 4, 6, &foreign)
                .is_err()
        );
        assert_eq!(source.load_rebuildable_forward_cell(64)?, 4);
        assert_eq!(mapping.read(64, 8)?, 4u64.to_le_bytes());
        let payload = source.pin_immutable_range(PAYLOAD, 4)?.unwrap();
        assert_eq!(value(&payload)?, VALUE);
        Ok(())
    }

    #[test]
    fn atomic_forward_cell_independent_aliases_have_one_null_append_winner() -> Result<()> {
        use super::super::super::StorageExecutionOwner;
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("cells");
        let alias = directory.path().join("alias");
        let mapping = FileBackedMapping::new_path(path.clone(), 4096)?;
        std::fs::hard_link(&path, &alias)?;
        let independent = FileBackedMapping::open_existing_path(alias)?;
        let owner = Arc::new(StorageExecutionOwner::new());
        owner.claim(vec![mapping.backing_lifetime_pin()?])?;
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let mut workers = Vec::new();
        for (source, replacement) in [(mapping.metadata_clone(), 2), (independent, 3)] {
            let owner = owner.clone();
            let barrier = barrier.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                source.compare_exchange_rebuildable_forward_cell_with_owner(
                    64,
                    0,
                    replacement,
                    &owner,
                )
            }));
        }
        barrier.wait();
        let mut winners = 0;
        for worker in workers {
            winners += usize::from(worker.join().unwrap()?);
        }
        assert_eq!(winners, 1);
        assert!(matches!(mapping.load_rebuildable_forward_cell(64)?, 2 | 3));
        Ok(())
    }

    #[test]
    fn atomic_forward_cell_writer_uses_shared_backing_exclusion() -> Result<()> {
        use super::super::super::StorageExecutionOwner;
        use std::sync::mpsc;
        let mapping = fixture()?;
        let source = mapping.metadata_clone();
        let owner = Arc::new(StorageExecutionOwner::new());
        owner.claim(vec![source.backing_lifetime_pin()?])?;
        let shared = mapping
            .inner
            .native_exclusion
            .mapping_bytes()
            .shared_cell(64)
            .unwrap();
        let (sent, received) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result =
                source.compare_exchange_rebuildable_forward_cell_with_owner(64, 0, 2, &owner);
            sent.send(result).unwrap();
        });
        let result =
            received.recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT);
        // Release before joining even on failure, so a regression does not leave a
        // blocked native test worker. A concurrent shared reader must not block CAS.
        drop(shared);
        worker.join().unwrap();
        assert!(result??);
        assert_eq!(mapping.load_rebuildable_forward_cell(64)?, 2);
        Ok(())
    }
}
