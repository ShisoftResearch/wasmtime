//! Real-file v4 authorities. Low-level fixture publication is deliberate: tests
//! exercise the reader's certificate boundary, not complete producer admission.
use super::*;
use crate::runtime::vm::block_region::PersistentGcRegion;

fn observe(
    r: &FileBackedMemoryBlockRegion,
    stream: u32,
) -> super::super::super::inventory::ObservedCaptureEndpoint {
    let reader = GcPageReader::from_region_view(&r.view()).unwrap();
    reader
        .with_region_view(0, |v| {
            let inventory = PhysicalInventory::scan(v, 0)?;
            inventory.observe_capture_endpoint(v, stream, None)
        })
        .unwrap()
}
fn endpoint_empty() -> CapturedEndpoint {
    CapturedEndpoint {
        last_log: None,
        next_log_sequence: 0,
        next_object_data_sequence: 0,
        next_undo_data_sequence: 0,
        application_commits: 0,
        next_txid: 1,
    }
}
fn set_state(values: &mut [ControlPayload], stream: u32, state: CapturedStreamState) {
    let ControlPayload::CaptureContract(c) = &mut values[0] else {
        panic!()
    };
    c.dependencies = CaptureDependencyPolicy::RetainImmutableLayouts;
    if let Some(s) = c.streams.iter_mut().find(|s| s.stream == stream) {
        s.state = state;
    } else {
        c.streams.push(CapturedStream {
            scope: c.regions[0],
            stream,
            state,
        });
        c.streams.sort_by_key(|s| (s.scope, s.stream));
    }
}
fn provisional(r: &mut FileBackedMemoryBlockRegion, stream: u32, txid: u32) {
    // Missing body is intentional: uncommitted bytes never become publications.
    let mut e = TxLogEntry::new(88, 1, txid << 1, 0, 0);
    e.set_role(TxLogEntryRole::TObjectPub);
    e.seal_crc32();
    let c = r.stream_cursor(stream);
    let b = r.append_log_entry(c, e).unwrap();
    r.flush_log_block(b).unwrap();
    r.fence().unwrap();
}
fn publish_id(
    r: &mut FileBackedMemoryBlockRegion,
    values: Vec<ControlPayload>,
    serial: u64,
    nonce: u64,
    control_txid: u32,
    carrier_txid: u32,
) {
    let id = ControlBatchId {
        scope: scope(r),
        serial,
        nonce,
    };
    let mut batch = ControlBatchAccumulator::new(id).unwrap();
    for (i, payload) in values.into_iter().enumerate() {
        let c = ControlCarrier {
            id,
            ordinal: i as u64 + 1,
            payload,
        };
        append(
            r,
            GC_CARRIER_STREAM,
            carrier_txid + i as u32,
            nonce,
            c.ordinal,
            c.encode().unwrap(),
        );
        batch.push(c).unwrap();
    }
    let (e, _) = batch.finish().unwrap();
    append(
        r,
        GC_CONTROL_STREAM,
        control_txid,
        serial,
        serial,
        e.encode().unwrap(),
    );
}
#[test]
fn v4_abandoned_provisional_has_no_fake_commit_and_no_body_read() {
    let (_d, mut r) = fixture();
    provisional(&mut r, 7, 3);
    let observed = observe(&r, 7);
    assert_eq!(observed.uncommitted_transactions, 1);
    assert!(observed.last_committed.is_none());
    let mut values = payloads(&r);
    set_state(
        &mut values,
        7,
        CapturedStreamState::Abandoned(AbandonedStream {
            endpoint: observed.endpoint,
            last_committed: None,
        }),
    );
    publish(&mut r, values);
    let b = read(&r).unwrap().unwrap();
    let p = b.replay_stream(scope(&r), 7).unwrap().unwrap();
    assert!(p.is_discharged());
    assert_eq!(p.baseline_application_commits(), 0);
    GcPageReader::from_region_view(&r.view())
        .unwrap()
        .with_region_view(0, |v| {
            p.validate_selected(&b, v)?;
            assert!(p.cursor(&b, v).is_err());
            Ok(())
        })
        .unwrap();
}
#[test]
fn v4_abandoned_stream_rejects_later_provisional_writer() {
    let (directory, mut r) = fixture();
    provisional(&mut r, 7, 3);
    let o = observe(&r, 7);
    let mut values = payloads(&r);
    set_state(
        &mut values,
        7,
        CapturedStreamState::Abandoned(AbandonedStream {
            endpoint: o.endpoint,
            last_committed: None,
        }),
    );
    publish(&mut r, values);
    let bundle = Arc::new(read(&r).unwrap().unwrap());
    let policy = r.prepare_append_policy(bundle, 0).unwrap();
    r.install_append_policy(policy).unwrap();
    r.refresh_from_image().unwrap();
    let path = directory.path().join("semantic");
    let before = std::fs::read(&path).unwrap();
    let mut entry = TxLogEntry::new(88, 1, 4 << 1, 0, 0);
    entry.set_role(TxLogEntryRole::TObjectPub);
    entry.seal_crc32();
    let cursor = r.stream_cursor(7);
    let error = r.append_log_entry(cursor, entry).unwrap_err();
    assert!(format!("{error:#}").contains("abandoned"), "{error:#}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(read(&r).unwrap().is_some());
}
#[test]
fn v4_pgc_reset_needs_no_terminal_manifest_and_allows_newer_metadata() {
    let (_d, mut r) = fixture();
    let mut values = payloads(&r);
    set_state(
        &mut values,
        PAGED_GC_STREAM,
        CapturedStreamState::SupersededPrefix(MaintenancePrefix {
            endpoint: endpoint_empty(),
            resume: MaintenanceResume::EmptyFrontier,
            replacement: MaintenanceReplacement::Pgc { through_epoch: 4 },
        }),
    );
    publish(&mut r, values);
    append(
        &mut r,
        PAGED_GC_STREAM,
        1,
        5,
        1,
        b"newer-pgc-payload".to_vec(),
    );
    let b = read(&r).unwrap().unwrap();
    assert!(b.pgc_supersession(scope(&r)).unwrap().is_some());
    let p = b
        .replay_stream(scope(&r), PAGED_GC_STREAM)
        .unwrap()
        .unwrap();
    GcPageReader::from_region_view(&r.view())
        .unwrap()
        .with_region_view(0, |v| {
            let start = p.maintenance_start(&b, v)?.unwrap();
            let physical = &b.inventory(scope(&r))?.streams[&PAGED_GC_STREAM];
            let mut cursor = CommittedStreamCursor::from_certified_prefix(v, 0, physical, &start)?;
            let mut n = 0;
            loop {
                let status = cursor.step(v, physical, 16, &mut |e| {
                    if let CommittedScanEvent::Entry { entry, .. } = e {
                        assert_eq!(entry.logical_id, 5);
                        n += 1;
                    }
                    Ok(())
                })?;
                if status.status == ScanStatus::Exhausted {
                    break;
                }
            }
            assert_eq!(n, 1);
            Ok(())
        })
        .unwrap();
}
#[test]
fn v4_pgc_reset_rejects_missing_required_successor() {
    let (_d, mut r) = fixture();
    let mut values = payloads(&r);
    set_state(
        &mut values,
        PAGED_GC_STREAM,
        CapturedStreamState::SupersededPrefix(MaintenancePrefix {
            endpoint: endpoint_empty(),
            resume: MaintenanceResume::RequiredTail(ControlLogPosition {
                block: 100,
                generation: 0,
                sequence: 0,
                entry: 0,
            }),
            replacement: MaintenanceReplacement::Pgc { through_epoch: 4 },
        }),
    );
    publish(&mut r, values);
    assert!(read(&r).is_err());
}
#[test]
fn v4_pgc_reset_rejects_reused_required_successor() {
    let (_d, mut r) = fixture();
    append(&mut r, PAGED_GC_STREAM, 1, 5, 1, b"future".to_vec());
    let o = observe(&r, PAGED_GC_STREAM);
    let mut pos = o.endpoint.last_log.unwrap();
    pos.entry = 0;
    pos.generation += 1;
    let mut values = payloads(&r);
    set_state(
        &mut values,
        PAGED_GC_STREAM,
        CapturedStreamState::SupersededPrefix(MaintenancePrefix {
            endpoint: endpoint_empty(),
            resume: MaintenanceResume::RequiredTail(pos),
            replacement: MaintenanceReplacement::Pgc { through_epoch: 4 },
        }),
    );
    publish(&mut r, values);
    assert!(read(&r).is_err());
}
#[test]
fn v4_current_control_cannot_cover_its_own_seal() {
    let (_d, mut r) = fixture();
    append(
        &mut r,
        GC_CONTROL_STREAM,
        0,
        1,
        1,
        b"old-unselected".to_vec(),
    );
    let o = observe(&r, GC_CONTROL_STREAM);
    let mut values = payloads(&r);
    set_state(
        &mut values,
        GC_CONTROL_STREAM,
        CapturedStreamState::SupersededPrefix(MaintenancePrefix {
            endpoint: o.endpoint,
            resume: MaintenanceResume::EmptyFrontier,
            replacement: MaintenanceReplacement::PreviousControl,
        }),
    );
    publish(&mut r, values);
    assert!(read(&r).is_err());
}
#[test]
fn v4_two_controls_retire_previous_log_and_data_extents() {
    let (_d, mut r) = fixture();
    let first = payloads(&r);
    publish(&mut r, first);
    assert!(read(&r).unwrap().is_some());
    for serial in [3u64, 4] {
        let mut old = Vec::new();
        let mut values = payloads(&r);
        let mut txids = Vec::new();
        let prior = read(&r).unwrap().unwrap();
        let observations = GcPageReader::from_region_view(&r.view())
            .unwrap()
            .with_region_view(0, |v| {
                let inv = PhysicalInventory::scan(v, 0)?;
                Ok(vec![
                    inv.observe_capture_endpoint(v, GC_CARRIER_STREAM, Some(&prior))?,
                    inv.observe_capture_endpoint(v, GC_CONTROL_STREAM, Some(&prior))?,
                ])
            })
            .unwrap();
        drop(prior);
        for ((stream, replacement), o) in [
            (GC_CARRIER_STREAM, MaintenanceReplacement::PreviousCarriers),
            (GC_CONTROL_STREAM, MaintenanceReplacement::PreviousControl),
        ]
        .into_iter()
        .zip(observations)
        {
            txids.push(o.endpoint.next_txid);
            let old_log = o.endpoint.last_log.unwrap();
            let reader = GcPageReader::from_region_view(&r.view()).unwrap();
            reader
                .with_region_view(0, |v| {
                    let inv = PhysicalInventory::scan(v, 0)?;
                    for &(b, g) in inv.streams[&stream].object_chunks.values() {
                        old.push((b, g, false));
                    }
                    Ok(())
                })
                .unwrap();
            old.push((old_log.block, old_log.generation, true));
            r.force_gc_stream_rollover_for_test(stream, true, true)
                .unwrap();
            let next = GcPageReader::from_region_view(&r.view())
                .unwrap()
                .with_region_view(0, |v| {
                    let inv = PhysicalInventory::scan(v, 0)?;
                    let b = inv.streams[&stream].logs.last().unwrap();
                    Ok(ControlLogPosition {
                        block: b.block,
                        generation: b.generation,
                        sequence: b.sequence,
                        entry: 0,
                    })
                })
                .unwrap();
            set_state(
                &mut values,
                stream,
                CapturedStreamState::SupersededPrefix(MaintenancePrefix {
                    endpoint: o.endpoint,
                    resume: MaintenanceResume::RequiredTail(next),
                    replacement,
                }),
            );
        }
        for p in &mut values {
            if let ControlPayload::Floors(f) = p {
                f.next_control_serial = serial + 1;
                f.next_attempt_nonce = serial + 20;
            }
        }
        publish_id(&mut r, values, serial, serial + 10, txids[1], txids[0]);
        let b = read(&r).unwrap().unwrap();
        assert_eq!(b.id().serial, serial);
        drop(b);
        for (block, generation, log) in old {
            assert!(r.gc_retire_generation(block, generation, log).unwrap());
            assert!(
                !r.gc_block_meta(block)
                    .unwrap()
                    .is_active_or_sealed()
                    .unwrap()
            );
        }
        assert_eq!(read(&r).unwrap().unwrap().id().serial, serial);
    }
}
