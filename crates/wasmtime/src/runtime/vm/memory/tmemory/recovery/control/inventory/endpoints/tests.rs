use super::super::super::semantic::SelectedControlCursor;
use super::super::super::{GC_CARRIER_STREAM, GC_CONTROL_STREAM};
use super::*;
use crate::runtime::transaction::persist::GcPageReader;
use crate::runtime::transaction::persist::gc_control::*;
use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;

fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let dir = tempfile::tempdir().unwrap();
    let r =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("endpoints"), 128).unwrap();
    (dir, r)
}
fn entry(id: u64, tx: u32, final_lp: bool, maintenance: bool) -> TxLogEntry {
    let mut e = TxLogEntry::new(id, tx, (tx << 1) | u32::from(final_lp), u32::MAX, 0);
    e.set_role(if maintenance {
        TxLogEntryRole::Gc
    } else {
        TxLogEntryRole::TMemoryUndo
    });
    e.seal_crc32();
    e
}
fn equal(a: &ObservedCaptureEndpoint, b: &ObservedCaptureEndpoint) {
    assert_eq!(a.endpoint, b.endpoint);
    assert_eq!(a.last_committed, b.last_committed);
    assert_eq!(a.uncommitted_transactions, b.uncommitted_transactions);
    assert_eq!(a.previous_discharge, b.previous_discharge);
}
fn stream_result(
    r: &FileBackedMemoryBlockRegion,
    inventory: &PhysicalInventory,
    stream: u32,
    selected: Option<&ValidatedControlBundle>,
    bytes: u64,
) -> ObservedCaptureEndpoint {
    let empty = PhysicalStream::default();
    let physical = inventory.streams.get(&stream).unwrap_or(&empty);
    let mut scan = StreamEndpointCursor::new(inventory, stream, selected).unwrap();
    loop {
        let p = scan
            .step(&r.view(), physical, ReadBudget { bytes, work: 1 })
            .unwrap();
        assert!(p.bytes <= bytes && p.work <= 1);
        assert!(p.work > 0);
        if p.done {
            return scan.finish().unwrap();
        }
    }
}

#[test]
fn ranged_capture_endpoints_match_raw_groups_same_txid_and_pending_high_floor() {
    let (_dir, mut r) = fixture();
    let stream = r.stream_cursor(7);
    for (id, tx, final_lp) in [
        (1, 3, false),
        (2, 3, true),
        (3, 3, true),
        (4, 4, false),
        (5, 6, true),
        (6, 29, false),
    ] {
        r.append_log_entry(stream, entry(id, tx, final_lp, false))
            .unwrap();
    }
    let inv = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let expected = inv.observe_capture_endpoint(&r.view(), 7, None).unwrap();
    assert_eq!(expected.endpoint.application_commits, 3);
    assert_eq!(expected.endpoint.next_txid, 30);
    assert_eq!(expected.uncommitted_transactions, 2);
    assert_eq!(expected.last_committed.unwrap().position.entry, 5);
    for bytes in [1, 56, 4096] {
        equal(&stream_result(&r, &inv, 7, None, bytes), &expected);
    }
}

#[test]
fn ranged_endpoint_empty_tail_is_physical_not_last_committed_boundary() {
    let (_dir, mut r) = fixture();
    let cursor = r.stream_cursor(7);
    r.append_log_entry(cursor, entry(1, 3, true, false))
        .unwrap();
    let tail = r.alloc_log_block(7, 1).unwrap();
    let inv = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let expected = inv.observe_capture_endpoint(&r.view(), 7, None).unwrap();
    for bytes in [1, 56] {
        let got = stream_result(&r, &inv, 7, None, bytes);
        equal(&got, &expected);
        assert_eq!(got.endpoint.last_log.unwrap().block, tail);
        assert_eq!(got.endpoint.last_log.unwrap().entry, 0);
        assert_eq!(got.last_committed.unwrap().position.sequence, 0);
    }
}

#[test]
fn ranged_endpoint_data_only_genesis_and_maintenance_are_not_app_commits() {
    let (_dir, mut r) = fixture();
    r.alloc_data_chunk(0x4000_0013, 0, 64).unwrap();
    for stream in [
        GC_CONTROL_STREAM,
        GC_CARRIER_STREAM,
        crate::runtime::transaction::PAGED_GC_STREAM,
    ] {
        let cursor = r.stream_cursor(stream);
        r.append_log_entry(cursor, entry(7, 3, false, true))
            .unwrap();
        r.append_log_entry(cursor, entry(8, 5, true, true)).unwrap();
    }
    let inv = PhysicalInventory::scan(&r.view(), 0).unwrap();
    for &stream in inv.streams.keys() {
        let expected = inv
            .observe_capture_endpoint(&r.view(), stream, None)
            .unwrap();
        let got = stream_result(&r, &inv, stream, None, 1);
        equal(&got, &expected);
        assert_eq!(got.endpoint.application_commits, 0);
        assert_eq!(got.last_committed, None);
        assert_eq!(got.uncommitted_transactions, u64::from(stream != 19));
    }
}

fn selection(r: &FileBackedMemoryBlockRegion) -> ControlSelection {
    let reader = GcPageReader::from_region_view(&r.view()).unwrap();
    let mut scan = SelectedControlCursor::new(reader, 0).unwrap();
    while !scan
        .step(ReadBudget {
            bytes: 4096,
            work: 256,
        })
        .unwrap()
        .done
    {}
    scan.finish().unwrap()
}
#[test]
fn capture_endpoint_coordinator_matches_actual_attempt_frontiers_at_one_byte() {
    let (_dir, mut r) = fixture();
    // Build application data-only genesis before control headers disable
    // unsealed application writes. The fixture deliberately has no selected C.
    r.alloc_data_chunk(0x4000_0013, 0, 64).unwrap();
    // Provisional control/carrier attempts still advance nonce/serial AND txid.
    for (stream, id, tx) in [(GC_CONTROL_STREAM, 31, 19), (GC_CARRIER_STREAM, 45, 23)] {
        let cursor = r.stream_cursor(stream);
        r.append_log_entry(cursor, entry(id, tx, false, true))
            .unwrap();
    }
    let selected = selection(&r);
    assert!(selected.selected().is_none());
    let reader = GcPageReader::from_region_view(&r.view()).unwrap();
    let mut scan = FinalCaptureEndpointsCursor::new(&selected).unwrap();
    loop {
        let p = scan
            .step(&reader, ReadBudget { bytes: 1, work: 1 })
            .unwrap();
        assert!(p.bytes <= 1 && p.work <= 1);
        if p.done {
            break;
        }
        assert!(p.work > 0);
    }
    let got = scan.finish().unwrap();
    let inv = selected.inventories()[0].as_ref();
    for &stream in inv.streams.keys() {
        equal(
            &got.endpoints[&(inv.scope, stream)],
            &inv.observe_capture_endpoint(&r.view(), stream, None)
                .unwrap(),
        );
    }
    let expected = inv.observe_control_frontiers(&r.view(), None).unwrap();
    assert_eq!(got.frontiers[&inv.scope], expected);
    let mut allocation = ControlAttemptCursor::allocation_only();
    while !allocation
        .step_ranged(&r.view(), inv, ReadBudget { bytes: 1, work: 1 })
        .unwrap()
        .done
    {}
    let metadata = allocation.finish().unwrap();
    use super::super::super::attempts::AttemptStream;
    assert!(metadata.entries(AttemptStream::Control).is_empty());
    assert!(metadata.entries(AttemptStream::Carrier).is_empty());
    assert_eq!(metadata.allocation_frontiers(None).unwrap(), expected);
    assert_eq!(
        (
            expected.next_control_serial,
            expected.next_attempt_nonce,
            expected.next_control_txid,
            expected.next_carrier_txid
        ),
        (32, 46, 20, 24)
    );
}

#[test]
fn ranged_endpoint_crc_failure_poison_coordinator_and_no_finished_facts() {
    let (_dir, mut r) = fixture();
    let mut bad = entry(1, 3, false, false);
    bad.crc32 ^= 1;
    let cursor = r.stream_cursor(7);
    r.append_log_entry(cursor, bad).unwrap();
    let selected = selection(&r);
    let reader = GcPageReader::from_region_view(&r.view()).unwrap();
    let mut scan = FinalCaptureEndpointsCursor::new(&selected).unwrap();
    loop {
        match scan.step(&reader, ReadBudget { bytes: 1, work: 1 }) {
            Ok(p) => assert!(!p.done),
            Err(e) => {
                assert!(e.to_string().contains("corrupt committed scan log entry"));
                break;
            }
        }
    }
    assert!(
        scan.step(&reader, ReadBudget { bytes: 56, work: 1 })
            .is_err()
    );
    assert!(scan.finish().is_err());
}

// Publish a real selected contract so tests exercise authenticated starts,
// rather than manufacturing selected facts or passing a trusted boolean.
fn publish(r: &mut FileBackedMemoryBlockRegion, app: CapturedStreamState) {
    publish_extra(r, app, None);
}
fn publish_extra(
    r: &mut FileBackedMemoryBlockRegion,
    app: CapturedStreamState,
    extra: Option<(u32, CapturedStreamState)>,
) {
    let application_commits = app.application_commits();
    let dependencies = if extra
        .as_ref()
        .is_some_and(|(_, state)| matches!(state, CapturedStreamState::SupersededPrefix(_)))
    {
        CaptureDependencyPolicy::RetainImmutableLayouts
    } else {
        CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc
    };
    let inv = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let scope = inv.scope;
    let genesis = |stream| CapturedStream {
        scope,
        stream,
        state: CapturedStreamState::GenesisRetained {
            first_log: None,
            next_log_sequence: 0,
            next_object_data_sequence: 0,
            next_undo_data_sequence: 0,
        },
    };
    let mut streams = vec![
        CapturedStream {
            scope,
            stream: 7,
            state: app,
        },
        genesis(GC_CARRIER_STREAM),
        genesis(GC_CONTROL_STREAM),
    ];
    if let Some((stream, state)) = extra {
        streams.push(CapturedStream {
            scope,
            stream,
            state,
        });
    }
    streams.sort_by_key(|s| (s.scope, s.stream));
    let values = vec![
        ControlPayload::CaptureContract(CaptureContract {
            regions: vec![scope],
            streams,
            dependencies,
        }),
        ControlPayload::Floors(ControlFloors {
            forgotten_application_commits: 0,
            scope,
            next_object_id: 100,
            next_stream_id: 8,
            next_copy_serial: 10,
            next_control_serial: 3,
            next_attempt_nonce: 11,
            next_gc_epoch: 10,
            application_commits,
        }),
    ];
    let id = ControlBatchId {
        scope,
        serial: 2,
        nonce: 7,
    };
    let mut batch = ControlBatchAccumulator::new(id).unwrap();
    for (i, payload) in values.into_iter().enumerate() {
        let carrier = ControlCarrier {
            id,
            ordinal: i as u64 + 1,
            payload,
        };
        append_gc(
            r,
            GC_CARRIER_STREAM,
            i as u32 + 1,
            id.nonce,
            carrier.ordinal,
            carrier.encode().unwrap(),
        );
        batch.push(carrier).unwrap();
    }
    let envelope = batch.finish().unwrap().0;
    append_gc(
        r,
        GC_CONTROL_STREAM,
        1,
        id.serial,
        id.serial,
        envelope.encode().unwrap(),
    );
}
fn append_gc(
    r: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    tx: u32,
    epoch: u64,
    sequence: u64,
    payload: Vec<u8>,
) {
    let record = RecoveredGcRecord {
        stream_id: stream,
        txid: tx,
        epoch,
        sequence,
        payload,
    }
    .encode()
    .unwrap();
    let data = r.stream_cursor(0x4000_0000 | stream);
    let location = r.append_data_record(data, &record).unwrap();
    let mut e = TxLogEntry::new(
        epoch,
        tx,
        (tx << 1) | 1,
        location.data_block,
        location.data_offset,
    );
    e.set_role(TxLogEntryRole::Gc);
    e.set_data_block_generation(r.view().block_meta(location.data_block).unwrap().generation)
        .unwrap();
    e.seal_crc32();
    r.flush_data_chunk(location.chunk_start_block).unwrap();
    r.fence().unwrap();
    let cursor = r.stream_cursor(stream);
    let log = r.append_log_entry(cursor, e).unwrap();
    r.flush_log_block(log).unwrap();
    r.fence().unwrap();
}
#[test]
fn selected_discharge_preserves_exact_endpoint_and_previous_batch() {
    let (_dir, mut r) = fixture();
    let cursor = r.stream_cursor(7);
    r.append_log_entry(cursor, entry(1, 29, false, false))
        .unwrap();
    let inv = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let before = inv.observe_capture_endpoint(&r.view(), 7, None).unwrap();
    publish(
        &mut r,
        CapturedStreamState::Abandoned(AbandonedStream {
            endpoint: before.endpoint.clone(),
            last_committed: before.last_committed,
        }),
    );
    let selection = selection(&r);
    let bundle = selection.selected().unwrap();
    let inv = &selection.inventories()[0];
    let expected = inv
        .observe_capture_endpoint(&r.view(), 7, Some(bundle))
        .unwrap();
    let got = stream_result(&r, inv, 7, Some(bundle), 1);
    equal(&got, &expected);
    assert_eq!(got.endpoint, before.endpoint);
    assert_eq!(got.previous_discharge, Some(bundle.id()));
    assert_eq!(got.uncommitted_transactions, 0);
}
#[test]
fn selected_genesis_and_control_frontiers_match_synchronous_at_tiny_budget() {
    let (_dir, mut r) = fixture();
    publish(
        &mut r,
        CapturedStreamState::GenesisRetained {
            first_log: None,
            next_log_sequence: 0,
            next_object_data_sequence: 0,
            next_undo_data_sequence: 0,
        },
    );
    let selection = selection(&r);
    let reader = GcPageReader::from_region_view(&r.view()).unwrap();
    let mut scan = FinalCaptureEndpointsCursor::new(&selection).unwrap();
    while !scan
        .step(&reader, ReadBudget { bytes: 1, work: 1 })
        .unwrap()
        .done
    {}
    let got = scan.finish().unwrap();
    let bundle = selection.selected().unwrap();
    let inv = &selection.inventories()[0];
    // Selected headerless genesis stream7 remains in the endpoint union.
    for stream in [7, GC_CARRIER_STREAM, GC_CONTROL_STREAM] {
        equal(
            &got.endpoints[&(inv.scope, stream)],
            &inv.observe_capture_endpoint(&r.view(), stream, Some(bundle))
                .unwrap(),
        );
    }
    assert_eq!(
        got.frontiers[&inv.scope],
        inv.observe_control_frontiers(&r.view(), Some(bundle))
            .unwrap()
    );
}

#[test]
fn selected_closed_cut_counts_only_uncovered_commits_and_pending_attempt() {
    let (_dir, mut r) = fixture();
    let cursor = r.stream_cursor(7);
    r.append_log_entry(cursor, entry(1, 3, true, false))
        .unwrap();
    let inv = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let before = inv.observe_capture_endpoint(&r.view(), 7, None).unwrap();
    let closed = before.last_committed.unwrap().position;
    publish(
        &mut r,
        CapturedStreamState::Closed(ControlCut {
            scope: inv.scope,
            stream: 7,
            closed,
            final_txid: 3,
            application_commits: 1,
            next_object_data_sequence: 0,
            next_undo_data_sequence: 0,
            resume: ControlResume::RetainedBoundary(closed),
        }),
    );
    let selected_before_append = selection(&r);
    let policy = r
        .prepare_append_policy(
            std::sync::Arc::clone(selected_before_append.selected().unwrap()),
            0,
        )
        .unwrap();
    r.install_append_policy(policy).unwrap();
    r.refresh_from_image().unwrap();
    r.append_log_entry(cursor, entry(2, 4, true, false))
        .unwrap();
    r.append_log_entry(cursor, entry(3, 17, false, false))
        .unwrap();
    let selection = selection(&r);
    let bundle = selection.selected().unwrap();
    let inv = &selection.inventories()[0];
    let expected = inv
        .observe_capture_endpoint(&r.view(), 7, Some(bundle))
        .unwrap();
    let got = stream_result(&r, inv, 7, Some(bundle), 1);
    equal(&got, &expected);
    assert_eq!(got.endpoint.application_commits, 2);
    assert_eq!(got.endpoint.next_txid, 18);
    assert_eq!(got.uncommitted_transactions, 1);
    assert_eq!(got.last_committed.unwrap().position.entry, 2);
}

#[test]
fn selected_maintenance_prefix_uses_actual_ranged_resume_start() {
    let (_dir, mut r) = fixture();
    let stream = crate::runtime::transaction::PAGED_GC_STREAM;
    publish_extra(
        &mut r,
        CapturedStreamState::GenesisRetained {
            first_log: None,
            next_log_sequence: 0,
            next_object_data_sequence: 0,
            next_undo_data_sequence: 0,
        },
        Some((
            stream,
            CapturedStreamState::SupersededPrefix(MaintenancePrefix {
                endpoint: CapturedEndpoint {
                    last_log: None,
                    next_log_sequence: 0,
                    next_object_data_sequence: 0,
                    next_undo_data_sequence: 0,
                    application_commits: 0,
                    next_txid: 1,
                },
                resume: MaintenanceResume::EmptyFrontier,
                replacement: MaintenanceReplacement::Pgc { through_epoch: 4 },
            }),
        )),
    );
    append_gc(&mut r, stream, 1, 5, 1, b"newer-pgc-payload".to_vec());
    let selection = selection(&r);
    let bundle = selection.selected().unwrap();
    let inv = &selection.inventories()[0];
    let expected = inv
        .observe_capture_endpoint(&r.view(), stream, Some(bundle))
        .unwrap();
    let got = stream_result(&r, inv, stream, Some(bundle), 1);
    equal(&got, &expected);
    assert_eq!(got.endpoint.next_txid, 2);
    assert_eq!(got.endpoint.application_commits, 0);
    assert_eq!(got.endpoint.last_log.unwrap().entry, 1);
}

#[test]
fn no_control_untrimmed_preflight_preserves_gap_before_bad_crc_failure_order() {
    let (_dir, mut r) = fixture();
    let mut bad = entry(1, 3, false, false);
    bad.crc32 ^= 1;
    let cursor = r.stream_cursor(7);
    r.append_log_entry(cursor, bad).unwrap();
    r.alloc_log_block(7, 2).unwrap();
    let inv = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let old = inv
        .observe_capture_endpoint(&r.view(), 7, None)
        .unwrap_err();
    assert!(
        old.to_string()
            .contains("raw capture history is not untrimmed")
    );
    let mut scan = StreamEndpointCursor::new(&inv, 7, None).unwrap();
    let index = &inv.streams[&7];
    let error = loop {
        match scan.step(&r.view(), index, ReadBudget { bytes: 1, work: 1 }) {
            Ok(p) => {
                assert_eq!(p.bytes, 0);
                assert_eq!(p.work, 1);
                assert!(!p.done);
            }
            Err(e) => break e,
        }
    };
    assert_eq!(error.to_string(), old.to_string());
}
