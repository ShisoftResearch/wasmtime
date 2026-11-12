use super::*;
use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;

fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let dir = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("semantic"), 128).unwrap();
    (dir, region)
}
fn scope(region: &FileBackedMemoryBlockRegion) -> ControlScope {
    let inc = region.view().storage_incarnation().unwrap();
    ControlScope {
        incarnation_high: inc.high,
        incarnation_low: inc.low,
        region: 0,
    }
}
fn genesis(scope: ControlScope, stream: u32) -> CapturedStream {
    CapturedStream {
        scope,
        stream,
        state: CapturedStreamState::GenesisRetained {
            first_log: None,
            next_log_sequence: 0,
            next_object_data_sequence: 0,
            next_undo_data_sequence: 0,
        },
    }
}
fn payloads(region: &FileBackedMemoryBlockRegion) -> Vec<ControlPayload> {
    let scope = scope(region);
    vec![
        ControlPayload::CaptureContract(CaptureContract {
            regions: vec![scope],
            streams: vec![
                genesis(scope, 7),
                genesis(scope, GC_CARRIER_STREAM),
                genesis(scope, GC_CONTROL_STREAM),
            ],
            dependencies: CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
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
            application_commits: 0,
        }),
        ControlPayload::Global {
            instance: Some(2),
            index: 3,
            version: 4,
            roots: vec![],
        },
        ControlPayload::Size {
            instance: Some(2),
            memory: 1,
            version: 5,
            pages: 8,
        },
    ]
}
fn append(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    txid: u32,
    epoch: u64,
    sequence: u64,
    payload: Vec<u8>,
) {
    let record = RecoveredGcRecord {
        stream_id: stream,
        txid,
        epoch,
        sequence,
        payload,
    }
    .encode()
    .unwrap();
    let data = region.stream_cursor(0x4000_0000 | stream);
    let location = region.append_data_record(data, &record).unwrap();
    let mut entry = TxLogEntry::new(
        epoch,
        txid,
        (txid << 1) | 1,
        location.data_block,
        location.data_offset,
    );
    entry.set_role(TxLogEntryRole::Gc);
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
    region.flush_data_chunk(location.chunk_start_block).unwrap();
    region.fence().unwrap();
    let cursor = region.stream_cursor(stream);
    let block = region.append_log_entry(cursor, entry).unwrap();
    region.flush_log_block(block).unwrap();
    region.fence().unwrap();
}
fn publish(region: &mut FileBackedMemoryBlockRegion, values: Vec<ControlPayload>) {
    let id = ControlBatchId {
        scope: scope(region),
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
        append(
            region,
            GC_CARRIER_STREAM,
            i as u32 + 1,
            id.nonce,
            carrier.ordinal,
            carrier.encode().unwrap(),
        );
        batch.push(carrier).unwrap();
    }
    let (envelope, _) = batch.finish().unwrap();
    append(
        region,
        GC_CONTROL_STREAM,
        1,
        id.serial,
        id.serial,
        envelope.encode().unwrap(),
    );
}
fn read(region: &FileBackedMemoryBlockRegion) -> Result<Option<ValidatedControlBundle>> {
    ValidatedControlBundle::read_selected(&GcPageReader::from_region_view(&region.view())?, 0)
}
#[test]
fn selected_bundle_exposes_typed_empty_root_size_and_genesis_without_prefix() {
    let (_dir, mut region) = fixture();
    assert!(read(&region).unwrap().is_none());
    let values = payloads(&region);
    publish(&mut region, values);
    let bundle = read(&region).unwrap().unwrap();
    assert_eq!(bundle.id().serial, 2);
    let root = bundle.roots().next().unwrap();
    assert_eq!(
        root.key(),
        PersistentRootKey::Global {
            instance: Some(2),
            global_index: 3
        }
    );
    assert_eq!(root.version(), 4);
    assert!(root.roots().is_empty());
    let size = bundle.sizes().next().unwrap();
    assert_eq!(
        (size.instance(), size.memory(), size.version(), size.pages()),
        (Some(2), 1, 5, 8)
    );
    assert!(bundle.replay_start(scope(&region), 7).unwrap().is_none());
    assert!(
        bundle
            .replay_start(scope(&region), GC_CARRIER_STREAM)
            .is_err()
    );
    assert_eq!(bundle.copies().count(), 0);
}
#[test]
fn selected_bundle_rejects_missing_contract_visible_omission_scope_and_floors() {
    for fault in 0..7 {
        let (_dir, mut region) = fixture();
        let mut values = payloads(&region);
        match fault {
            0 => {
                values.remove(0);
            }
            1 => {
                if let ControlPayload::CaptureContract(c) = &mut values[0] {
                    c.streams.retain(|s| s.stream != GC_CONTROL_STREAM);
                }
            }
            2 => {
                if let ControlPayload::CaptureContract(c) = &mut values[0] {
                    let mut extra = c.regions[0];
                    extra.region = 1;
                    c.regions.push(extra);
                }
            }
            3 => {
                values.remove(1);
            }
            4 => {
                if let ControlPayload::Floors(f) = &mut values[1] {
                    f.application_commits = 1;
                }
            }
            5 => {
                if let ControlPayload::Floors(f) = &mut values[1] {
                    f.next_attempt_nonce = 7;
                }
            }
            _ => {
                if let ControlPayload::CaptureContract(c) = &mut values[0] {
                    c.streams.push(genesis(c.regions[0], 0x1fff_fffe));
                }
            }
        }
        publish(&mut region, values);
        assert!(read(&region).is_err(), "fault {fault}");
    }
}
#[test]
fn genesis_none_accepts_future_zero_chain_but_not_nonzero_start() {
    for sequence in [0, 1] {
        let (_dir, mut region) = fixture();
        let values = payloads(&region);
        publish(&mut region, values);
        let bundle = Arc::new(read(&region).unwrap().unwrap());
        let policy = region.prepare_append_policy(bundle, 0).unwrap();
        region.install_append_policy(policy).unwrap();
        region.refresh_from_image().unwrap();
        let block = region.alloc_log_block(7, 0).unwrap();
        if sequence != 0 {
            // Corrupt a valid post-seal zero allocation at the physical-image
            // boundary, rather than bypassing the writer's restored floor.
            let mut header = region.view().log_block_header(block).unwrap();
            header.block_seq = sequence;
            region
                .write(block as usize * BLOCK_SIZE, &header.as_bytes())
                .unwrap();
        }
        assert_eq!(read(&region).is_err(), sequence != 0);
    }
}
#[test]
fn transition_preserves_absent_previous_inventory_and_all_data_floors() {
    let (_dir, mut region) = fixture();
    let values = payloads(&region);
    publish(&mut region, values);
    let bundle = read(&region).unwrap().unwrap();
    let floors: Vec<_> = bundle.floors().cloned().collect();
    assert!(
        bundle
            .validate_transition(bundle.contract(), &floors)
            .is_ok()
    );
    let mut missing = bundle.contract().clone();
    missing.streams.remove(0);
    assert!(bundle.validate_transition(&missing, &floors).is_err());
    let mut lower = floors.clone();
    lower[0].next_object_id -= 1;
    assert!(
        bundle
            .validate_transition(bundle.contract(), &lower)
            .is_err()
    );
    assert!(bundle.validate_transition(bundle.contract(), &[]).is_err());
}

// Parser fixture: the sealed carrier is the publication evidence being tested.
// Deliberately absent object bytes prove metadata admission does not materialize.
fn carried_certificate(region: &FileBackedMemoryBlockRegion) -> GcCopyCertificate {
    use crate::runtime::transaction::persist::{GcObjectRecordRef, GcPublicationOrigin};
    let scope = scope(region);
    let initial = GcObjectRecordRef {
        incarnation_high: scope.incarnation_high,
        incarnation_low: scope.incarnation_low,
        region: 0,
        chunk: 90,
        block: 90,
        generation: 0,
        offset: 32,
        len: 64,
        object: 41,
        version: 3,
        layout: 7,
        checksum: 99,
    };
    let certificate = GcCopyCertificate {
        serial: 1,
        epoch: 1,
        predecessor_serial: 0,
        kind: 6,
        origin: GcPublicationOrigin {
            stream: 7,
            txid: 1,
            final_log_block: 80,
            final_log_generation: 0,
            final_log_sequence: 0,
            final_log_entry: 0,
            publication_ordinal: 0,
            initial,
        },
        expected: initial,
        replacement: GcObjectRecordRef {
            chunk: 91,
            block: 91,
            ..initial
        },
    };
    // Select the valid base proof format before individual tests inject faults.
    #[cfg(feature = "transaction-address-offset")]
    let certificate = GcCopyCertificate {
        replacement: certificate.expected,
        ..certificate
    };
    certificate
}

#[cfg(feature = "transaction-address-offset")]
fn carried_chain_member(certificate: GcCopyCertificate) -> ControlPayload {
    // This parser-only fixture deliberately has no object body. Declare its
    // committed outcome in the sealed control payload, without reading or
    // fabricating a body to satisfy metadata-only semantic admission.
    ControlPayload::ChainMember(
        crate::runtime::transaction::persist::gc_control::ChainMember {
            reference: certificate.replacement,
            publication: crate::runtime::transaction::direct_chain::DirectPublicationKey {
                stream: certificate.origin.stream,
                transaction: certificate.origin.txid,
            },
            timestamp: 3,
            predecessor: 0,
            committed: true,
            current_chain: true,
        },
    )
}

fn closed_payloads(region: &FileBackedMemoryBlockRegion) -> Vec<ControlPayload> {
    let mut values = payloads(region);
    if let ControlPayload::CaptureContract(c) = &mut values[0] {
        c.streams[0].state = CapturedStreamState::Closed(ControlCut {
            scope: c.regions[0],
            stream: 7,
            closed: ControlLogPosition {
                block: 80,
                generation: 0,
                sequence: 0,
                entry: 1,
            },
            final_txid: 1,
            application_commits: 1,
            next_object_data_sequence: 3,
            next_undo_data_sequence: 5,
            resume: ControlResume::FullyRetiredEmpty {
                next_log_sequence: 1,
            },
        });
    }
    if let ControlPayload::Floors(f) = &mut values[1] {
        f.application_commits = 1;
    }
    let certificate = carried_certificate(region);
    #[cfg(feature = "transaction-address-offset")]
    values.push(carried_chain_member(certificate));
    // Keep Copy last: fault cases below replace precisely this certificate.
    values.push(ControlPayload::Copy(certificate.encode().unwrap()));
    values
}
#[test]
fn carried_witness_requires_selected_closure_and_preserves_exact_certificate() {
    let (_dir, mut region) = fixture();
    let certificate = carried_certificate(&region);
    let values = closed_payloads(&region);
    publish(&mut region, values);
    let bundle = read(&region).unwrap().unwrap();
    let witness = bundle.copies().next().unwrap();
    assert_eq!(*witness.certificate(), certificate);
    assert_eq!(witness.batch(), bundle.id());
    #[cfg(feature = "transaction-address-offset")]
    {
        let member = bundle.chain_members().next().unwrap();
        assert_eq!(member.reference, certificate.replacement);
        assert!(member.committed && member.current_chain);
        assert_eq!(member.publication.stream, certificate.origin.stream);
        assert_eq!(member.publication.transaction, certificate.origin.txid);
        assert_eq!(member.timestamp, 3);
        assert_eq!(member.predecessor, 0);
    }
    let start = bundle.replay_start(scope(&region), 7).unwrap().unwrap();
    assert_eq!(
        start.resume(),
        CertifiedResume::EmptyFrontier {
            next_log_sequence: 1,
            next_object_data_sequence: 3,
            next_undo_data_sequence: 5,
        }
    );
}

#[cfg(feature = "transaction-address-offset")]
#[test]
fn carried_certificate_requires_exact_member_and_explicit_committed_outcome() {
    for fault in ["missing", "aborted", "publication", "reference", "detached"] {
        let (_dir, mut region) = fixture();
        let mut values = closed_payloads(&region);
        if fault == "missing" {
            values.retain(|p| !matches!(p, ControlPayload::ChainMember(_)));
        } else {
            let member = values
                .iter_mut()
                .find_map(|payload| match payload {
                    ControlPayload::ChainMember(member) => Some(member),
                    _ => None,
                })
                .unwrap();
            match fault {
                "aborted" => member.committed = false,
                "publication" => member.publication.transaction += 1,
                "reference" => member.reference.checksum ^= 1,
                "detached" => member.current_chain = false,
                _ => unreachable!(),
            }
        }
        // Every input has a real CRC-valid carrier group and final main LP.
        // Rejection must come from selected membership semantics, not absence
        // of body bytes (which this metadata-only fixture deliberately omits).
        publish(&mut region, values);
        let before = region.view().read(0, region.view().bytes_len()).unwrap();
        let error = read(&region).unwrap_err();
        let needle = if fault == "missing" {
            "selected object certificate lacks chain membership"
        } else {
            "selected object certificate differs from chain membership"
        };
        assert!(
            format!("{error:#}").contains(needle),
            "fault {fault}: {error:#}"
        );
        assert_eq!(
            region.view().read(0, region.view().bytes_len()).unwrap(),
            before
        );
    }
}
#[test]
fn carried_witness_rejects_missing_origin_coverage_wrong_scope_and_conflicting_canonical() {
    for fault in 0..4 {
        let (_dir, mut region) = fixture();
        let mut values = closed_payloads(&region);
        let mut certificate = carried_certificate(&region);
        match fault {
            0 => {
                if let ControlPayload::CaptureContract(c) = &mut values[0] {
                    c.streams[0] = genesis(c.regions[0], 7);
                }
                if let ControlPayload::Floors(f) = &mut values[1] {
                    f.application_commits = 0;
                }
            }
            1 => {
                certificate.origin.initial.incarnation_high ^= 1;
                certificate.expected.incarnation_high ^= 1;
                certificate.replacement.incarnation_high ^= 1;
                *values.last_mut().unwrap() = ControlPayload::Copy(certificate.encode().unwrap());
            }
            2 => {
                certificate.origin.final_log_generation += 1;
                *values.last_mut().unwrap() = ControlPayload::Copy(certificate.encode().unwrap());
            }
            _ => {
                certificate.serial = 2;
                certificate.origin.txid = 2;
                values.push(ControlPayload::Copy(certificate.encode().unwrap()));
            }
        }
        publish(&mut region, values);
        assert!(read(&region).is_err(), "fault {fault}");
    }
}
#[test]
fn newest_committed_incomplete_bundle_never_falls_back_to_valid_bundle() {
    let (_dir, mut region) = fixture();
    let values = payloads(&region);
    publish(&mut region, values);
    assert!(read(&region).unwrap().is_some());
    let id = ControlBatchId {
        scope: scope(&region),
        serial: 3,
        nonce: 8,
    };
    let (envelope, _) = ControlBatchAccumulator::new(id).unwrap().finish().unwrap();
    append(
        &mut region,
        GC_CONTROL_STREAM,
        2,
        3,
        3,
        envelope.encode().unwrap(),
    );
    assert!(read(&region).is_err());
}
#[test]
fn transition_rejects_closed_to_genesis_and_independent_data_floor_regression() {
    let (_dir, mut region) = fixture();
    let values = closed_payloads(&region);
    publish(&mut region, values);
    let bundle = read(&region).unwrap().unwrap();
    let floors: Vec<_> = bundle.floors().cloned().collect();
    for fault in 0..4 {
        let mut next = bundle.contract().clone();
        if fault == 0 {
            next.streams[0] = genesis(next.regions[0], 7);
        } else if let CapturedStreamState::Closed(c) = &mut next.streams[0].state {
            match fault {
                1 => c.next_object_data_sequence -= 1,
                2 => c.next_undo_data_sequence -= 1,
                _ => c.final_txid += 1,
            }
        }
        assert!(
            bundle.validate_transition(&next, &floors).is_err(),
            "fault {fault}"
        );
    }
}
#[test]
fn genesis_some_requires_exact_anchor_even_when_current_chain_starts_zero() {
    let (_dir, mut region) = fixture();
    let block = region.alloc_log_block(7, 0).unwrap();
    let mut values = payloads(&region);
    if let ControlPayload::CaptureContract(c) = &mut values[0] {
        c.streams[0].state = CapturedStreamState::GenesisRetained {
            first_log: Some(ControlLogPosition {
                block,
                generation: 99,
                sequence: 0,
                entry: 0,
            }),
            next_log_sequence: 1,
            next_object_data_sequence: 0,
            next_undo_data_sequence: 0,
        };
    }
    publish(&mut region, values);
    assert!(read(&region).is_err());
}
#[test]
fn genesis_none_future_provisional_entry_is_not_capture_authority_or_reader_error() {
    let (_dir, mut region) = fixture();
    let values = payloads(&region);
    publish(&mut region, values);
    let bundle = Arc::new(read(&region).unwrap().unwrap());
    let policy = region.prepare_append_policy(bundle, 0).unwrap();
    region.install_append_policy(policy).unwrap();
    region.refresh_from_image().unwrap();
    let cursor = region.stream_cursor(7);
    let mut entry = TxLogEntry::new(0, 1, 2, 0, 0);
    entry.set_role(TxLogEntryRole::TMemoryUndo);
    entry.seal_crc32();
    let block = region.append_log_entry(cursor, entry).unwrap();
    region.flush_log_block(block).unwrap();
    region.fence().unwrap();
    let bundle = read(&region).unwrap().unwrap();
    assert!(bundle.replay_start(scope(&region), 7).unwrap().is_none());
    // This constructor leaves rollback to ordinary recovery, and must not
    // reuse strict capture's rejection of an unresolved transaction tail.
}

#[test]
fn transition_empty_log_floor_survives_resume_changes_and_cut_advance() {
    let (_dir, mut region) = fixture();
    let values = closed_payloads(&region);
    publish(&mut region, values);
    let bundle = read(&region).unwrap().unwrap();
    let mut floors: Vec<_> = bundle.floors().cloned().collect();
    floors[0].application_commits += 1;
    for fault in 0..4 {
        let mut next = bundle.contract().clone();
        if let CapturedStreamState::Closed(c) = &mut next.streams[0].state {
            match fault {
                0 => c.resume = ControlResume::RetainedBoundary(c.closed),
                1 => {
                    c.resume = ControlResume::FullyRetiredEmpty {
                        next_log_sequence: 0,
                    }
                }
                2 => {
                    c.closed.entry += 1;
                    c.application_commits += 1;
                }
                _ => {
                    c.closed.sequence += 1;
                    c.closed.block += 1;
                    c.application_commits += 1;
                    c.resume = ControlResume::FullyRetiredEmpty {
                        next_log_sequence: 1,
                    };
                }
            }
        }
        assert!(
            bundle.validate_transition(&next, &floors).is_err(),
            "fault {fault}"
        );
    }
    let mut next = bundle.contract().clone();
    if let CapturedStreamState::Closed(c) = &mut next.streams[0].state {
        c.closed.sequence += 1;
        c.closed.block += 1;
        c.application_commits += 1;
        c.resume = ControlResume::FullyRetiredEmpty {
            next_log_sequence: 2,
        };
    }
    bundle.validate_transition(&next, &floors).unwrap();
}

#[test]
fn advancing_application_cut_requires_more_commits_but_relocation_stays_zero() {
    let (_dir, mut region) = fixture();
    let mut values = closed_payloads(&region);
    if let ControlPayload::CaptureContract(c) = &mut values[0] {
        let CapturedStreamState::Closed(mut cut) = c.streams[0].state.clone() else {
            unreachable!()
        };
        cut.stream = GC_RELOCATION_STREAM;
        cut.closed.block = 81;
        cut.application_commits = 0;
        c.streams.push(CapturedStream {
            scope: cut.scope,
            stream: cut.stream,
            state: CapturedStreamState::Closed(cut),
        });
    }
    publish(&mut region, values);
    let bundle = read(&region).unwrap().unwrap();
    let floors: Vec<_> = bundle.floors().cloned().collect();
    for stream in [7, GC_RELOCATION_STREAM] {
        let mut next = bundle.contract().clone();
        let entry = next
            .streams
            .iter_mut()
            .find(|s| s.stream == stream)
            .unwrap();
        if let CapturedStreamState::Closed(c) = &mut entry.state {
            c.closed.sequence += 1;
            c.closed.block += 1;
            c.resume = ControlResume::FullyRetiredEmpty {
                next_log_sequence: 2,
            };
        }
        assert_eq!(
            bundle.validate_transition(&next, &floors).is_err(),
            stream == 7
        );
    }
}

mod v4;

mod forgetting;

mod empty_pgc;

#[cfg(not(feature = "transaction-gc-offset-moving"))]
mod selection;
