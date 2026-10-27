use super::super::*;
use super::*;

fn make_recording() -> (
    MultiRegionDurableLogBackend<RecordingRegion>,
    [Arc<Mutex<RecordingRegionState>>; 2],
) {
    let states = [
        Arc::new(Mutex::new(RecordingRegionState::default())),
        Arc::new(Mutex::new(RecordingRegionState::default())),
    ];
    let regions = states
        .iter()
        .map(|state| {
            DurableRegionLog::new(
                RecordingRegion::new(state.clone(), false, false, false),
                None,
            )
            .unwrap()
        })
        .collect();
    (
        MultiRegionDurableLogBackend {
            backend_id: next_multi_region_backend_id(),
            regions,
            selection: RegionSelection::Pinned(1),
            placements: vec![RegionPlacement::default(); 2],
            last_planned_recovery_worker_counts: Mutex::new(Vec::new()),
            last_recovery_timing: Mutex::new(None),
        },
        states,
    )
}
fn marker(backend: &mut impl TxDurableLogBackend) -> PendingCommitLogEntry {
    let publication = PendingPublication {
        logical_id: 0x1000_0000_0000_002a,
        version: 7,
        kind: 1,
        type_layout_id: 0,
        payload: vec![5; 8],
        bumps_object_granule_version: false,
    };
    let bytes = crate::runtime::transaction::persist::encode_data_record(&publication).unwrap();
    let pointer = backend
        .append_data_record(7, DurableDataStream::ObjectPublication, &bytes)
        .unwrap();
    backend.flush_data().unwrap();
    backend.fence().unwrap();
    let mut entry = TxLogEntry::new(
        publication.logical_id,
        7,
        11 << 1,
        pointer.data_block,
        pointer.data_offset,
    );
    entry
        .set_data_block_generation(pointer.data_block_generation)
        .unwrap();
    entry.seal_crc32();
    let receipt = backend.append_log_entry(7, entry).unwrap();
    backend.flush_log().unwrap();
    backend.fence().unwrap();
    PendingCommitLogEntry {
        receipt,
        logical_id: publication.logical_id,
        version: 7,
        chunk_start_block: pointer.chunk_start_block,
        data_block: pointer.data_block,
        data_offset: pointer.data_offset,
        data_block_generation: pointer.data_block_generation,
        durable_region_index: pointer.durable_region_index,
        role: TxLogEntryRole::TObjectPub,
    }
}

#[test]
fn commit_receipt_multi_region_changed_selection_marks_flushes_and_fences_actual_region() {
    let (mut backend, states) = make_recording();
    let marker = marker(&mut backend);
    assert_eq!(marker.durable_region_index, 1);
    assert_eq!(marker.receipt.region(), 1);
    let before0 = {
        let s = states[0].lock().unwrap();
        (s.flush_log_count, s.fence_count)
    };
    let before1 = {
        let s = states[1].lock().unwrap();
        (s.flush_log_count, s.fence_count)
    };
    backend.selection = RegionSelection::Pinned(0); // changed thread/NUMA placement
    backend.mark_last_log_entry_committed(7, marker).unwrap();
    backend.flush_log_for(marker.receipt).unwrap();
    backend.fence_for(marker.receipt).unwrap();
    let after0 = {
        let s = states[0].lock().unwrap();
        (s.flush_log_count, s.fence_count)
    };
    let after1 = {
        let s = states[1].lock().unwrap();
        (s.flush_log_count, s.fence_count)
    };
    assert_eq!(before0, after0);
    assert_eq!(after1, (before1.0 + 1, before1.1 + 1));
    // Marker/data disagreement fails before invoking any region mutation.
    let mut mismatch = marker;
    mismatch.durable_region_index = 0;
    assert!(backend.mark_last_log_entry_committed(7, mismatch).is_err());
}

#[test]
fn commit_receipt_multi_region_data_and_log_route_mismatch_is_rejected() {
    let (mut backend, _states) = make_recording();
    let pointer = backend
        .append_data_record(7, DurableDataStream::ObjectPublication, &[0; 32])
        .unwrap();
    backend.selection = RegionSelection::Pinned(0);
    let mut entry = TxLogEntry::new(41, 7, 11 << 1, pointer.data_block, pointer.data_offset);
    entry.seal_crc32();
    let receipt = backend.append_log_entry(7, entry).unwrap();
    let mismatch = PendingCommitLogEntry {
        receipt,
        logical_id: 41,
        version: 7,
        chunk_start_block: pointer.chunk_start_block,
        data_block: pointer.data_block,
        data_offset: pointer.data_offset,
        data_block_generation: pointer.data_block_generation,
        durable_region_index: pointer.durable_region_index,
        role: TxLogEntryRole::TObjectPub,
    };
    assert_ne!(receipt.region(), pointer.durable_region_index);
    assert!(backend.mark_last_log_entry_committed(7, mismatch).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn commit_receipt_multi_region_actual_files_reopen_correct_commit_after_placement_change() {
    use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;
    let directory = tempfile::tempdir().unwrap();
    let paths = [directory.path().join("zero"), directory.path().join("one")];
    let regions = paths
        .iter()
        .map(|path| FileBackedMemoryBlockRegion::create_for_test(path, 64).unwrap())
        .collect();
    let mut backend =
        MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(regions).unwrap();
    backend.selection = RegionSelection::Pinned(1);
    let marker = marker(&mut backend);
    let native = marker.receipt.native_receipt().unwrap();
    backend.selection = RegionSelection::Pinned(0);
    backend.mark_last_log_entry_committed(7, marker).unwrap();
    backend.flush_log_for(marker.receipt).unwrap();
    backend.fence_for(marker.receipt).unwrap();
    backend.mark_last_log_entry_committed(7, marker).unwrap(); // same-LP lost-ack retry
    backend.flush_log_for(marker.receipt).unwrap();
    backend.fence_for(marker.receipt).unwrap();
    drop(backend);
    let zero = FileBackedMemoryBlockRegion::open_for_test(&paths[0]).unwrap();
    assert!(
        crate::runtime::vm::block_region::discover_streams(&zero.view())
            .unwrap()
            .iter()
            .all(|s| s.stream_id != 7)
    );
    let one = FileBackedMemoryBlockRegion::open_for_test(&paths[1]).unwrap();
    let entry = one
        .view()
        .log_block_entry(native.block(), native.entry())
        .unwrap();
    assert_eq!(entry.tx_meta, (11 << 1) | 1);
    assert!(entry.validate_crc32());
}
