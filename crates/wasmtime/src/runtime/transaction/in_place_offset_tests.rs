//! In-place homes on persistent offsets with Undo or Redo logging
//! (`docs/shisoft/2026-11-20-inplace-offset-design.md`, phases 1 to 3).
//!
//! Design D1: an object's one record is its home for its whole life (between
//! moving epochs). A commit that promotes a new object still updates the
//! existing objects in place, and their home after-images name the promoted
//! record. Every home stays a singleton version chain.
//!
//! Redo's delayed installs over offset homes are in [`redo`]; MVCC
//! snapshots over offset homes (phase 3) are in [`mvcc`]; the offset moving
//! epoch over them (phase 4) is in [`moving`].

use super::in_place_home_tests::{call, get, link_module, open, root_record_offset};
use crate::prelude::*;
use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;

mod leftover;
#[cfg(feature = "transaction-gc-offset-moving")]
mod moving;
#[cfg(feature = "transaction-mvcc")]
mod mvcc;
#[cfg(feature = "transaction-logging-redo")]
mod redo;

/// The record at `header_offset` of the log at `path` is a singleton chain:
/// the check every home overwrite makes (`validate_direct_home_frame`).
fn assert_singleton_home(path: &std::path::Path, header_offset: u64) -> Result<()> {
    use crate::runtime::vm::block_region::GcDataRecordHeader as TxDataRecordHeader;
    let image = FileBackedMemoryBlockRegion::open_for_test(path)?;
    let at = usize::try_from(header_offset)?;
    let outer = TxDataRecordHeader::from_bytes(&image.read(at, core::mem::size_of::<TxDataRecordHeader>())?)?;
    crate::runtime::transaction::persist::validate_direct_home_frame(
        &mut |offset, len| image.read(offset, len),
        at,
        usize::try_from(outer.payload_len)?,
    )
}

/// A promotion commit keeps the parent's home (D1), later updates of the
/// parent and of the promoted child go in place, and a reopen selects the
/// same home; the home remains a singleton chain throughout.
#[test]
fn a_promotion_commit_keeps_the_parent_home() -> Result<()> {
    let (engine, module) = link_module()?;
    let directory = tempfile::tempdir()?;
    let log = directory.path().join("log");
    let home;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        home = root_record_offset(&store)?;
        call(&mut store, &instance, "link", 2)?;
        assert_eq!(get(&mut store, &instance)?, (2, 102));
        assert_eq!(root_record_offset(&store)?, home, "a promotion commit moved the home");
        call(&mut store, &instance, "set_child", 7)?;
        call(&mut store, &instance, "link", 3)?;
        assert_eq!(get(&mut store, &instance)?, (3, 103));
        assert_eq!(root_record_offset(&store)?, home);
    }
    assert_singleton_home(&log, home)?;
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(get(&mut store, &instance)?, (3, 103));
    assert_eq!(root_record_offset(&store)?, home, "reopen selected another home");
    call(&mut store, &instance, "set_child", 9)?;
    assert_eq!(get(&mut store, &instance)?, (3, 9));
    drop((store, instance));
    assert_singleton_home(&log, home)?;
    Ok(())
}

/// The frame check refuses a record that is not a singleton chain: a home
/// whose forward cell names a successor.
#[test]
fn a_home_with_a_successor_is_refused() -> Result<()> {
    let (engine, module) = link_module()?;
    let directory = tempfile::tempdir()?;
    let log = directory.path().join("log");
    let home;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        home = root_record_offset(&store)?;
    }
    assert_singleton_home(&log, home)?;
    let mut image = FileBackedMemoryBlockRegion::open_for_test(&log)?;
    let at = usize::try_from(home)?;
    let outer = crate::runtime::vm::block_region::GcDataRecordHeader::from_bytes(&image.read(at, 24)?)?;
    let aux = at + 24 + usize::try_from(outer.payload_len)?;
    let cell = crate::runtime::transaction::persist::direct_chain_format::forward_cell_offset(aux)?;
    image.write(cell, &1u64.to_le_bytes())?;
    let error = assert_singleton_home(&log, home).unwrap_err();
    assert!(format!("{error:#}").contains("successor"), "{error:#}");
    Ok(())
}
