//! Independent mappings must share byte-access exclusion, not just admission.
use super::*;
use std::sync::TryLockError;
use std::sync::mpsc::{self, TryRecvError};

const CELL: usize = 64; // The live forwarding cell is eight-byte aligned.
const BEFORE: u64 = 0x1111_2222_3333_4444;
const AFTER: u64 = 0xaaaa_bbbb_cccc_dddd;

fn owned_pair() -> Result<(tempfile::TempDir, FileBackedMapping, FileBackedMapping)> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("backing");
    let alias_path = directory.path().join("alias");
    let owner = Arc::new(StorageExecutionOwner::new());
    let mut writer =
        FileBackedMapping::new_path_with_execution_owner(path.clone(), 4096, Some(owner.clone()))?;
    writer.write(CELL, &BEFORE.to_le_bytes())?;
    std::fs::hard_link(&path, &alias_path)?;
    let reader =
        FileBackedMapping::open_existing_path_with_execution_owner(alias_path, Some(owner))?;
    // These are independent mmap windows, rather than clones of one inner.
    assert!(!Arc::ptr_eq(&writer.inner, &reader.inner));
    assert_eq!(
        writer.storage_coordination_key()?,
        reader.storage_coordination_key()?
    );
    Ok((directory, writer, reader))
}

#[test]
fn independent_opens_share_exclusion_by_actual_backing_not_path() -> Result<()> {
    let (directory, writer, reader) = owned_pair()?;
    assert!(Arc::ptr_eq(
        &writer.inner.native_exclusion,
        &reader.inner.native_exclusion,
    ));
    let metadata = reader.metadata_clone();
    assert!(metadata.requested_execution_owner()?.is_none());

    // A replaced pathname denotes another inode and must not reuse its lock.
    let path = directory.path().join("backing");
    std::fs::remove_file(&path)?;
    let replacement = FileBackedMapping::new_path(path, 4096)?;
    assert_ne!(
        writer.storage_coordination_key()?,
        replacement.storage_coordination_key()?
    );
    metadata.with_mapped_slice(0, 128, &mut |bytes| {
        assert_eq!(&bytes[CELL..CELL + 8], &BEFORE.to_le_bytes());
        assert!(matches!(
            writer.inner.native_exclusion.mapping_bytes().try_write(),
            Err(TryLockError::WouldBlock)
        ));
        // An unrelated file remains writable while the original is borrowed.
        assert!(
            replacement
                .inner
                .native_exclusion
                .mapping_bytes()
                .try_write()
                .is_ok()
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn independent_broad_scan_excludes_an_owned_byte_writer() -> Result<()> {
    let (_directory, writer, reader) = owned_pair()?;
    let source: Arc<dyn MappedRegionSource> = Arc::new(reader.metadata_clone());
    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let mut worker = None;
    let mut writer = Some(writer);

    // Use a broad metadata scan, not merely an eight-byte cell reader. This
    // callback must retain exclusive byte exclusion for its entire borrowed slice.
    source.with_mapped_slice(0, 128, &mut |bytes| {
        assert_eq!(&bytes[CELL..CELL + 8], &BEFORE.to_le_bytes());
        let mut writer = writer.take().unwrap();
        assert!(matches!(
            writer.inner.native_exclusion.mapping_bytes().try_write(),
            Err(TryLockError::WouldBlock)
        ));
        let started_tx = started_tx.clone();
        let finished_tx = finished_tx.clone();
        worker = Some(std::thread::spawn(move || -> Result<()> {
            started_tx.send(())?;
            writer.write(CELL, &AFTER.to_le_bytes())?;
            finished_tx.send(())?;
            Ok(())
        }));
        started_rx.recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)?;
        assert_eq!(finished_rx.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(&bytes[CELL..CELL + 8], &BEFORE.to_le_bytes());
        Ok(())
    })?;
    finished_rx.recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)?;
    worker.unwrap().join().unwrap()?;
    assert_eq!(reader.read(CELL, 8)?, AFTER.to_le_bytes());
    Ok(())
}

#[test]
fn independent_reader_cannot_observe_a_split_cell_copy() -> Result<()> {
    let (_directory, writer, reader) = owned_pair()?;
    let (half_tx, half_rx) = mpsc::channel();
    let (finish_tx, finish_rx) = mpsc::channel();
    let native = reader.inner.native_exclusion.clone();

    // Deliberately decompose a copy exactly as MappingCell.tla does. Both the
    // native cell store and ordinary writes take these locks in this order.
    let writer = std::thread::spawn(move || -> Result<()> {
        let _mutation = writer.native_mutation_guard()?;
        let _bytes = writer
            .inner
            .native_exclusion
            .mapping_bytes()
            .write()
            .unwrap();
        let mut memory = writer.inner.memory.write();
        // SAFETY: byte-access exclusion covers every independent mapping; the
        // local write guard keeps this mmap alive throughout the partial copy.
        let bytes = unsafe { memory.as_mut() };
        let after = AFTER.to_le_bytes();
        bytes[CELL..CELL + 4].copy_from_slice(&after[..4]);
        half_tx.send(())?;
        finish_rx.recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)?;
        bytes[CELL + 4..CELL + 8].copy_from_slice(&after[4..]);
        Ok(())
    });
    half_rx.recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)?;
    assert!(matches!(
        native.mapping_bytes().try_read(),
        Err(TryLockError::WouldBlock)
    ));

    let (started_tx, started_rx) = mpsc::channel();
    let (observed_tx, observed_rx) = mpsc::channel();
    let reader = std::thread::spawn(move || -> Result<()> {
        started_tx.send(())?;
        observed_tx.send(reader.read(0, 128)?)?;
        Ok(())
    });
    started_rx.recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)?;
    assert_eq!(observed_rx.try_recv(), Err(TryRecvError::Empty));
    finish_tx.send(())?;
    let bytes =
        observed_rx.recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)?;
    assert_eq!(&bytes[CELL..CELL + 8], &AFTER.to_le_bytes());
    writer.join().unwrap()?;
    reader.join().unwrap()?;
    Ok(())
}
