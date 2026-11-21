//! Isolated-file projection tests plus public entrypoint tests using real GC
//! permits and capture barriers authenticated to actual mapped backing files.
use super::super::super::{TMemory, TxLogEntry, TxLogEntryRole, packed_granule_domain};
use super::*;
use crate::runtime::transaction::persistent_root_logical_id;
use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;
use crate::runtime::vm::memory::tmemory::recovery::test_support;
use crate::runtime::vm::pack_tmemory_size_logical_id;

fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let dir = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("capture"), 128).unwrap();
    (dir, region)
}
fn global(index: u32) -> u64 {
    persistent_root_logical_id(PersistentRootKey::Global {
        instance: Some(2),
        global_index: index,
    })
    .unwrap()
}
fn append_lp(region: &mut FileBackedMemoryBlockRegion, mut entry: TxLogEntry) {
    entry.seal_crc32();
    let cursor = region.stream_cursor(7);
    let block = region.append_log_entry(cursor, entry).unwrap();
    region.flush_log_block(block).unwrap();
    region.fence().unwrap();
}
fn publication(
    region: &mut FileBackedMemoryBlockRegion,
    logical: u64,
    version: u32,
    txid: u32,
    final_lp: bool,
    payload: &[u8],
) -> TxLogEntry {
    let bytes = TMemory::encode_publication_data_record(
        logical,
        version,
        packed_granule_domain(logical).unwrap() as u16,
        0,
        payload,
    )
    .unwrap();
    let data = region.stream_cursor(0x4000_0007);
    let location = region.append_data_record(data, &bytes).unwrap();
    region.flush_data_chunk(location.chunk_start_block).unwrap();
    region.fence().unwrap();
    let mut entry = TxLogEntry::new(
        logical,
        version,
        (txid << 1) | u32::from(final_lp),
        location.data_block,
        location.data_offset,
    );
    entry.set_role(TxLogEntryRole::TObjectPub);
    entry
        .set_data_block_generation(
            region
                .view()
                .block_meta(location.data_block)
                .unwrap()
                .generation,
        )
        .unwrap();
    entry.seal_crc32();
    append_lp(region, entry);
    entry
}
// The moving format retains the exact keyed physical slot, including an
// explicit 16-byte null global. Its table clear still contains ZERO slots.
fn expected_null_global(index: u32, version: u32) -> ControlPayload {
    #[cfg(feature = "transaction-gc-offset-moving")]
    {
        ControlPayload::physical_root(
            crate::runtime::transaction::persist::direct_move::DirectMoveRoot {
                key: PersistentRootKey::Global {
                    instance: Some(2),
                    global_index: index,
                },
                version,
                slots: vec![[0; 16]],
            },
        )
    }
    #[cfg(not(feature = "transaction-gc-offset-moving"))]
    {
        ControlPayload::Global {
            instance: Some(2),
            index,
            version,
            roots: vec![],
        }
    }
}
fn project(region: &FileBackedMemoryBlockRegion) -> Result<CapturedNonobjects> {
    read_projection(&GcPageReader::from_region_view(&region.view())?, 0)
}
#[test]
fn typed_projection_preserves_null_global_empty_table_and_scoped_size_versions() {
    let (_dir, mut region) = fixture();
    // Deliberately superseded malformed body: no referent is needed/read.
    publication(&mut region, global(3), 1, 1, true, &[0xff]);
    publication(
        &mut region,
        global(3),
        2,
        2,
        true,
        &test_support::null_root(),
    );
    let table = ControlPayload::Table {
        instance: Some(4),
        table: 5,
        element: 6,
        version: 7,
        roots: vec![],
    };
    let table_logical = persistent_root_logical_id(table.root_key().unwrap().unwrap()).unwrap();
    publication(&mut region, table_logical, 7, 3, true, &[]);
    let size = pack_tmemory_size_logical_id(Some(8), 9).unwrap();
    publication(&mut region, size, 10, 4, true, &11u64.to_le_bytes());
    let projection = project(&region).unwrap();
    assert_eq!(projection.selected_batch(), None);
    assert_eq!(projection.payloads().len(), 3);
    assert!(projection.payloads().contains(&expected_null_global(3, 2)));
    #[cfg(feature = "transaction-gc-offset-moving")]
    let expected_table = ControlPayload::physical_root(
        crate::runtime::transaction::persist::direct_move::DirectMoveRoot {
            key: table.root_key().unwrap().unwrap(),
            version: 7,
            slots: vec![],
        },
    );
    #[cfg(not(feature = "transaction-gc-offset-moving"))]
    let expected_table = table;
    assert!(projection.payloads().contains(&expected_table));
    assert!(projection.into_payloads().contains(&ControlPayload::Size {
        instance: Some(8),
        memory: 9,
        version: 10,
        pages: 11
    }));
}
#[test]
fn capture_rejects_terminal_provisional_and_abandoned_transaction_before_later_commit() {
    for later_commit in [false, true] {
        let (_dir, mut region) = fixture();
        publication(
            &mut region,
            global(0),
            1,
            1,
            false,
            &test_support::null_root(),
        );
        if later_commit {
            publication(
                &mut region,
                global(1),
                1,
                2,
                true,
                &test_support::null_root(),
            );
        }
        assert!(project(&region).is_err());
    }
}
#[test]
fn capture_accepts_complete_multi_entry_transaction_then_next_commit() {
    let (_dir, mut region) = fixture();
    publication(
        &mut region,
        global(0),
        1,
        1,
        false,
        &test_support::null_root(),
    );
    publication(
        &mut region,
        global(1),
        1,
        1,
        true,
        &test_support::null_root(),
    );
    publication(
        &mut region,
        global(2),
        1,
        2,
        true,
        &test_support::null_root(),
    );
    assert_eq!(project(&region).unwrap().payloads().len(), 3);
}
#[test]
fn obsolete_bad_body_is_not_read_but_latest_bad_body_is_fatal() {
    let (_dir, mut region) = fixture();
    publication(&mut region, global(0), 1, 1, true, &[0xff]);
    publication(
        &mut region,
        global(0),
        2,
        2,
        true,
        &test_support::null_root(),
    );
    assert_eq!(
        project(&region).unwrap().payloads(),
        &[expected_null_global(0, 2)]
    );
    publication(&mut region, global(0), 3, 3, true, &[0xff]);
    assert!(project(&region).is_err());
}
#[test]
fn older_canonical_conflict_at_same_body_pointer_is_not_hidden_by_newer_version() {
    let (_dir, mut region) = fixture();
    let mut first = publication(
        &mut region,
        global(0),
        1,
        1,
        true,
        &test_support::null_root(),
    );
    first.tx_meta = (2 << 1) | 1;
    append_lp(&mut region, first);
    publication(
        &mut region,
        global(0),
        2,
        3,
        true,
        &test_support::null_root(),
    );
    assert!(project(&region).is_err());
}
#[test]
fn empty_storage_projection_has_no_invented_bindings_or_authority() {
    let (_dir, region) = fixture();
    let projection = project(&region).unwrap();
    assert!(projection.payloads().is_empty());
    assert_eq!(projection.selected_batch(), None);
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    assert!(read_projection(&reader, 1).is_err());
}

#[test]
fn latest_missing_publication_is_fatal_without_older_fallback() {
    let (_dir, mut region) = fixture();
    publication(
        &mut region,
        global(0),
        1,
        1,
        true,
        &test_support::null_root(),
    );
    let mut missing = TxLogEntry::new(global(0), 2, (2 << 1) | 1, 127, 0);
    missing.set_role(TxLogEntryRole::TObjectPub);
    append_lp(&mut region, missing);
    assert!(project(&region).is_err());
}

#[test]
fn fresh_selected_control_failure_is_not_treated_as_unsealed_capture() {
    use super::super::GC_CONTROL_STREAM;
    use crate::runtime::transaction::persist::RecoveredGcRecord;
    let (_dir, mut region) = fixture();
    publication(
        &mut region,
        global(0),
        1,
        1,
        true,
        &test_support::null_root(),
    );
    let bytes = RecoveredGcRecord {
        stream_id: GC_CONTROL_STREAM,
        txid: 1,
        epoch: 2,
        sequence: 2,
        payload: vec![0xff],
    }
    .encode()
    .unwrap();
    let cursor = region.stream_cursor(0x4000_0000 | GC_CONTROL_STREAM);
    let location = region.append_data_record(cursor, &bytes).unwrap();
    region.flush_data_chunk(location.chunk_start_block).unwrap();
    region.fence().unwrap();
    let mut lp = TxLogEntry::new(2, 1, 3, location.data_block, location.data_offset);
    lp.set_role(TxLogEntryRole::Gc);
    lp.set_data_block_generation(
        region
            .view()
            .block_meta(location.data_block)
            .unwrap()
            .generation,
    )
    .unwrap();
    lp.seal_crc32();
    let cursor = region.stream_cursor(GC_CONTROL_STREAM);
    let block = region.append_log_entry(cursor, lp).unwrap();
    region.flush_log_block(block).unwrap();
    region.fence().unwrap();
    assert!(project(&region).is_err());
}

#[test]
fn fresh_selected_plan_captures_post_seal_root_and_checks_transaction_completeness() {
    use crate::runtime::vm::block_region::selected_known_fixture;
    use std::sync::Arc;
    let (_dir, mut region, selected) = selected_known_fixture();
    let selected_id = selected.id();
    let policy = region.prepare_append_policy(Arc::new(selected), 0).unwrap();
    region.install_append_policy(policy).unwrap();
    region.refresh_from_image().unwrap();
    publication(
        &mut region,
        global(0),
        1,
        1,
        true,
        &test_support::null_root(),
    );
    let projection = project(&region).unwrap();
    assert_eq!(projection.selected_batch(), Some(selected_id));
    assert_eq!(projection.payloads(), &[expected_null_global(0, 1)]);
    publication(
        &mut region,
        global(1),
        1,
        2,
        false,
        &test_support::null_root(),
    );
    assert!(project(&region).is_err());
}

#[test]
fn real_barrier_captures_same_file_alias_and_excludes_writer_leases() {
    use crate::runtime::transaction::TransactionRegionRuntime;
    let (dir, mut region) = fixture();
    publication(
        &mut region,
        global(0),
        1,
        1,
        true,
        &test_support::null_root(),
    );
    let alias = FileBackedMemoryBlockRegion::open_for_test(&dir.path().join("capture")).unwrap();
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let alias_reader = GcPageReader::from_region_view(&alias.view()).unwrap();
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc().unwrap();
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader).unwrap();
    let captured = CapturedNonobjects::read(&barrier, &alias_reader, 0).unwrap();
    assert_eq!(captured.payloads(), &[expected_null_global(0, 1)]);
    let inc = region.view().storage_incarnation().unwrap();
    let scope = ControlScope {
        incarnation_high: inc.high,
        incarnation_low: inc.low,
        region: 0,
    };
    let slot = alias.append_policy_slot().unwrap();
    assert!(slot.acquire_writer(scope).is_err());
    assert!(runtime.begin_user_transaction_region().is_err());
    drop(barrier);
    drop(permit);
    let writer = slot.acquire_writer(scope).unwrap();
    drop(writer);
}

#[test]
fn real_barrier_rejects_cloned_incarnation_with_different_backing_file() {
    use crate::runtime::transaction::TransactionRegionRuntime;
    let (dir, region) = fixture();
    let clone_path = dir.path().join("cloned-capture");
    std::fs::copy(dir.path().join("capture"), &clone_path).unwrap();
    let cloned = FileBackedMemoryBlockRegion::open_for_test(&clone_path).unwrap();
    assert_eq!(
        region.view().storage_incarnation().unwrap(),
        cloned.view().storage_incarnation().unwrap()
    );
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let clone_reader = GcPageReader::from_region_view(&cloned.view()).unwrap();
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc().unwrap();
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader).unwrap();
    assert!(CapturedNonobjects::read(&barrier, &clone_reader, 0).is_err());
    assert!(
        CapturedNonobjects::read(&barrier, &reader, 0)
            .unwrap()
            .payloads()
            .is_empty()
    );
}

#[test]
fn real_barrier_requires_no_active_writer_and_failure_does_not_leave_capture_held() {
    use crate::runtime::transaction::TransactionRegionRuntime;
    let (_dir, region) = fixture();
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let inc = region.view().storage_incarnation().unwrap();
    let scope = ControlScope {
        incarnation_high: inc.high,
        incarnation_low: inc.low,
        region: 0,
    };
    let slot = region.append_policy_slot().unwrap();
    let writer = slot.acquire_writer(scope).unwrap();
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc().unwrap();
    assert!(CaptureBarrier::acquire(&runtime, &permit, &reader).is_err());
    drop(writer);
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader).unwrap();
    assert!(
        CapturedNonobjects::read(&barrier, &reader, 0)
            .unwrap()
            .payloads()
            .is_empty()
    );
}

#[test]
fn real_barrier_rejects_foreign_runtime_permit() {
    use crate::runtime::transaction::TransactionRegionRuntime;
    let (_dir, region) = fixture();
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let runtime = TransactionRegionRuntime::new_for_test();
    let other = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc().unwrap();
    assert!(CaptureBarrier::acquire(&other, &permit, &reader).is_err());
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader).unwrap();
    CapturedNonobjects::read(&barrier, &reader, 0).unwrap();
}

#[test]
fn real_selected_barrier_preserves_policy_revision_during_projection() {
    use crate::runtime::transaction::TransactionRegionRuntime;
    use crate::runtime::vm::block_region::selected_known_fixture;
    use std::sync::Arc;
    let (_dir, region, selected) = selected_known_fixture();
    let id = selected.id();
    let policy = region.prepare_append_policy(Arc::new(selected), 0).unwrap();
    region.install_append_policy(policy.clone()).unwrap();
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let slot = region.append_policy_slot().unwrap();
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc().unwrap();
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader).unwrap();
    let revision = slot.revision().unwrap();
    // Reinstalling the exact same batch may be an idempotent no-op; it must
    // never advance the cohort revision while capture is held.
    if let Ok(installed) = slot.install(policy.clone()) {
        assert_eq!(installed, revision);
    }
    assert_eq!(slot.revision().unwrap(), revision);
    assert_eq!(
        CapturedNonobjects::read(&barrier, &reader, 0)
            .unwrap()
            .selected_batch(),
        Some(id)
    );
    drop(barrier);
    drop(permit);
    slot.install(policy).unwrap();
}
