//! The identity value does not replace a live File owner or fresh view checks.
use super::*;
use core::mem::size_of;
use std::os::unix::fs::MetadataExt;

fn descriptor_key(mapping: &FileBackedMapping) -> Result<StorageCoordinationKey> {
    let metadata = mapping.inner.file.metadata()?;
    Ok(StorageCoordinationKey::File {
        device: metadata.dev(),
        inode: metadata.ino(),
        generation: file_inode_generation(&mapping.inner.file, &mapping.inner.path)?,
    })
}

#[test]
fn live_file_key_survives_path_replacement_and_unlink() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("live");
    let moved = directory.path().join("moved");
    let mut mapping = FileBackedMapping::new_path(path.clone(), 4096)?;
    let alias = FileBackedMapping::open_existing_path(path.clone())?;
    mapping.write(0, b"original")?;
    let original = mapping.storage_coordination_key()?;
    assert_eq!(original, descriptor_key(&mapping)?);
    assert_eq!(alias.storage_coordination_key()?, original);

    std::fs::rename(&path, &moved)?;
    let mut replacement = FileBackedMapping::new_path(path.clone(), 4096)?;
    replacement.write(0, b"replaced")?;
    std::fs::remove_file(&moved)?;

    assert_eq!(mapping.storage_coordination_key()?, original);
    assert_eq!(alias.storage_coordination_key()?, original);
    assert_eq!(descriptor_key(&mapping)?, original);
    let replacement_key = replacement.storage_coordination_key()?;
    assert_eq!(replacement_key, descriptor_key(&replacement)?);
    assert_ne!(replacement_key, original);
    assert_eq!(
        file_backed_region_storage_coordination_key(&path)?,
        replacement_key
    );
    assert_eq!(mapping.read(0, 8)?.as_slice(), b"original");
    assert_eq!(alias.read(0, 8)?.as_slice(), b"original");
    assert_eq!(replacement.read(0, 8)?.as_slice(), b"replaced");
    Ok(())
}

#[test]
fn same_file_key_keeps_current_range_checks_after_grow_and_shrink() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut mapping = FileBackedMapping::new_path(directory.path().join("geometry"), 4096)?;
    let alias = mapping.clone();
    let key = mapping.storage_coordination_key()?;
    assert!(alias.storage_coordination_key_for_range(4096, 1).is_err());

    mapping.remap_len(8192)?;
    assert_eq!(alias.len(), 8192);
    assert_eq!(alias.storage_coordination_key()?, key);
    assert_eq!(
        alias.storage_coordination_key_for_range(4096, 1)?,
        Some((key.clone(), 4096))
    );
    assert!(alias.storage_coordination_key_for_range(8192, 1).is_err());

    mapping.remap_len(4096)?;
    assert_eq!(alias.len(), 4096);
    assert_eq!(alias.storage_coordination_key()?, key);
    assert!(alias.storage_coordination_key_for_range(4096, 1).is_err());
    assert_eq!(descriptor_key(&mapping)?, key);
    Ok(())
}

#[test]
fn same_file_key_does_not_freeze_region_incarnation() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut native =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("incarnation"), 32)?;
    let reader = MappedGcReadBackend::from_view(&native.view())?;
    let original_incarnation = BlockRegionBackendView::new(&reader).storage_incarnation()?;
    let key = native.storage_coordination_key()?;
    let mut header = RegionHeader::from_bytes(native.mapping.read(0, size_of::<RegionHeader>())?)?;
    let replacement_incarnation = fresh_storage_incarnation();
    assert_ne!(replacement_incarnation, original_incarnation);
    header.storage_incarnation = replacement_incarnation;
    native.mapping.write(0, &header.as_bytes())?;

    assert_eq!(native.storage_coordination_key()?, key);
    assert_eq!(
        BlockRegionBackendView::new(&reader).storage_incarnation()?,
        replacement_incarnation
    );
    assert_eq!(descriptor_key(&native.mapping)?, key);
    Ok(())
}

#[test]
fn actual_backing_pin_survives_mapping_drop_but_coordinator_does_not_pin_mapping() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("pinned");
    let mapping = FileBackedMapping::new_path(path.clone(), 4096)?;
    let original = mapping.storage_coordination_key()?;
    let mapping_lifetime = Arc::downgrade(&mapping.inner);
    let coordinator = mapping.inner.native_exclusion.clone();
    let pin = mapping.backing_lifetime_pin()?;
    std::fs::remove_file(&path)?;
    drop(mapping);

    // A coordinator token alone does not retain the mapping. The separate pin
    // owns the actual duplicated File and keeps the unlinked inode alive.
    assert!(mapping_lifetime.upgrade().is_none());
    pin.validate_key()?;
    assert_eq!(pin.key(), &original);
    let replacement = FileBackedMapping::new_path(path, 4096)?;
    assert_ne!(replacement.storage_coordination_key()?, original);
    assert_eq!(
        replacement.storage_coordination_key()?,
        descriptor_key(&replacement)?
    );
    drop(pin);
    assert!(mapping_lifetime.upgrade().is_none());
    drop(coordinator);
    Ok(())
}
