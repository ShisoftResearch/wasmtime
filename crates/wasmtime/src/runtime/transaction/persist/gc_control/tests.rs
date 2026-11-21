use super::*;
use crate::runtime::transaction::persist::{GcObjectRecordRef, GcPublicationOrigin};

fn id() -> ControlBatchId {
    ControlBatchId {
        scope: ControlScope {
            incarnation_high: 1,
            incarnation_low: 2,
            region: 3,
        },
        serial: 4,
        nonce: 5,
    }
}
fn certificate() -> [u8; 264] {
    let initial = GcObjectRecordRef {
        incarnation_high: 7,
        incarnation_low: 8,
        region: if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            0
        } else {
            9
        },
        chunk: 10,
        block: 10,
        generation: 2,
        offset: 32,
        len: 64,
        object: 41,
        version: 3,
        layout: 7,
        checksum: 99,
    };
    GcCopyCertificate {
        serial: 6,
        epoch: 3,
        predecessor_serial: 0,
        kind: 6,
        origin: GcPublicationOrigin {
            stream: 11,
            txid: 1,
            final_log_block: 12,
            final_log_generation: 2,
            final_log_sequence: 4,
            final_log_entry: 2,
            publication_ordinal: 3,
            initial,
        },
        expected: initial,
        replacement: if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            initial
        } else {
            GcObjectRecordRef {
                chunk: 20,
                block: 20,
                ..initial
            }
        },
    }
    .encode()
    .unwrap()
}
fn cut() -> ControlCut {
    let closed = ControlLogPosition {
        block: 7,
        generation: 2,
        sequence: 3,
        entry: 4,
    };
    ControlCut {
        scope: id().scope,
        stream: 11,
        closed,
        final_txid: 5,
        application_commits: 6,
        next_object_data_sequence: 7,
        next_undo_data_sequence: 11,
        resume: ControlResume::RetainedBoundary(closed),
    }
}
fn floors() -> ControlFloors {
    ControlFloors {
        forgotten_application_commits: 0,
        scope: id().scope,
        next_object_id: 100,
        next_stream_id: 12,
        next_copy_serial: 7,
        next_control_serial: 5,
        next_attempt_nonce: 6,
        next_gc_epoch: 4,
        application_commits: 6,
    }
}
fn payloads() -> Vec<ControlPayload> {
    vec![
        ControlPayload::Copy(certificate()),
        ControlPayload::Global {
            instance: Some(2),
            index: 7,
            version: 3,
            roots: vec![41],
        },
        ControlPayload::Table {
            instance: Some(2),
            table: 3,
            element: 19,
            version: 4,
            roots: vec![],
        },
        ControlPayload::Size {
            instance: Some(2),
            memory: 3,
            version: 5,
            pages: 8,
        },
        ControlPayload::Cut(cut()),
        ControlPayload::Floors(floors()),
    ]
}
fn carriers() -> Vec<ControlCarrier> {
    payloads()
        .into_iter()
        .enumerate()
        .map(|(i, payload)| ControlCarrier {
            id: id(),
            ordinal: i as u64 + 1,
            payload,
        })
        .collect()
}
fn accumulate(records: Vec<ControlCarrier>) -> ControlBatchAccumulator {
    let mut acc = ControlBatchAccumulator::new(id()).unwrap();
    for c in records {
        acc.push(c).unwrap();
    }
    acc
}

#[test]
fn exact_certificate_and_all_typed_payloads_round_trip() {
    for c in carriers() {
        let bytes = c.encode().unwrap();
        assert_eq!(ControlCarrier::decode(&bytes).unwrap(), c);
        assert_eq!(
            u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize,
            bytes.len()
        );
        if let ControlPayload::Copy(original) = c.payload {
            assert_eq!(&bytes[CARRIER_BYTES..], &original);
        }
    }
    let (e, records) = accumulate(carriers()).finish().unwrap();
    assert_eq!(e.total, 6);
    let mut expected_counts = [0; CONTROL_CLASS_COUNT];
    expected_counts[..6].fill(1);
    assert_eq!(e.counts, expected_counts);
    assert_eq!(ControlEnvelope::decode(&e.encode().unwrap()).unwrap(), e);
    assert_eq!(accumulate(records.clone()).verify(&e).unwrap(), records);
}

#[test]
fn closure_is_ordered_by_ordinal_not_arrival_and_preserves_empty_table() {
    let (expected, records) = accumulate(carriers()).finish().unwrap();
    let mut reversed = records.clone();
    reversed.reverse();
    assert_eq!(accumulate(reversed).verify(&expected).unwrap(), records);
    assert!(
        matches!(&records[2].payload,ControlPayload::Table{roots,version:4,..} if roots.is_empty())
    );
    let mut reordered = records;
    reordered[0].ordinal = 2;
    reordered[1].ordinal = 1;
    assert!(accumulate(reordered).verify(&expected).is_err());
}

#[test]
fn empty_batch_sha256_has_independent_known_answer() {
    let (e, records) = accumulate(vec![]).finish().unwrap();
    assert!(records.is_empty());
    assert_eq!(e.total, 0);
    // Independent Python hashlib answers, not hashes of the Rust encoder:
    // sha256(domain + struct.pack("<8sIQQIQQ", magic, length, 1,2,3,4,5)
    //        + bytes(8 + classes*8 + 32)).
    // v4: length=144, classes=7; v8/v9: length=184, classes=12.
    // Domains: closure-v4\0, closure-v8-chain-members\0, closure-v9-normalized-members\0,
    // each prefixed by "wasmtime-transaction-control-"; magic=GCSL000{v}.
    #[cfg(not(feature = "transaction-address-offset"))]
    assert_eq!(
        e.digest,
        [
            0x2c, 0x02, 0x34, 0x74, 0x61, 0xcd, 0xdd, 0x1a, 0xfc, 0x57, 0xed, 0x1b, 0x33, 0xbf,
            0x1a, 0x0b, 0xe3, 0x4d, 0xe8, 0x36, 0x97, 0xc5, 0x69, 0x77, 0x59, 0x3d, 0xd2, 0xa3,
            0xb8, 0x43, 0xba, 0xb4
        ]
    );
    #[cfg(all(
        feature = "transaction-address-offset",
        not(feature = "transaction-gc-offset-moving")
    ))]
    assert_eq!(
        e.digest,
        [
            0xd0, 0xd8, 0xae, 0xdf, 0x8f, 0x35, 0x6d, 0x45, 0xbb, 0x2c, 0x27, 0x70, 0x5d, 0xc6,
            0x2b, 0xbb, 0x52, 0x1c, 0x2e, 0x25, 0x5e, 0x81, 0xc8, 0xa8, 0xae, 0x8e, 0xb5, 0x4e,
            0x5d, 0x55, 0x00, 0x14
        ]
    );
    #[cfg(feature = "transaction-gc-offset-moving")]
    assert_eq!(
        e.digest,
        [
            0x62, 0x71, 0x5a, 0xe0, 0xfd, 0x98, 0xa0, 0xc9, 0xbb, 0x55, 0x87, 0x08, 0x21, 0xc2,
            0x56, 0x11, 0x60, 0xd0, 0xf2, 0x75, 0x5d, 0xf2, 0x4d, 0xf1, 0x78, 0x0f, 0xfd, 0xf6,
            0xcc, 0xf9, 0x48, 0x31
        ]
    );
    assert!(accumulate(vec![]).verify(&e).is_ok());
}

#[test]
fn duplicate_ordinal_poisoning_and_holes_cannot_close() {
    let c = carriers().remove(0);
    let mut acc = accumulate(vec![c.clone()]);
    assert!(acc.push(c).is_err());
    assert!(acc.finish().is_err());
    let mut records = carriers();
    records.remove(2);
    assert!(accumulate(records).finish().is_err());
    let (e, _) = accumulate(carriers()).finish().unwrap();
    let mut missing_last = carriers();
    missing_last.pop();
    assert!(accumulate(missing_last).verify(&e).is_err());
    let mut zero = carriers().remove(0);
    zero.ordinal = 0;
    assert!(zero.encode().is_err());
}

#[test]
fn nonce_scope_serial_and_abandoned_retry_cannot_mix() {
    for field in 0..5 {
        let mut bad = carriers().remove(0);
        match field {
            0 => bad.id.nonce += 1,
            1 => bad.id.serial += 1,
            2 => bad.id.scope.region += 1,
            3 => bad.id.scope.incarnation_high += 1,
            _ => bad.id.scope.incarnation_low += 1,
        }
        let mut acc = accumulate(vec![]);
        assert!(acc.push(bad).is_err());
        assert!(acc.finish().is_err());
    }
    let (seal, _) = accumulate(carriers()).finish().unwrap();
    let mut retry = carriers();
    retry.remove(0);
    let mut acc = accumulate(retry);
    let mut abandoned = carriers().remove(0);
    abandoned.id.nonce -= 1;
    assert!(acc.push(abandoned).is_err());
    assert!(acc.verify(&seal).is_err());
}

#[test]
fn normalized_keys_reject_duplicate_versions_cuts_and_floor_scopes() {
    for index in 0..6 {
        let mut records = carriers();
        let mut duplicate = records[index].clone();
        duplicate.ordinal = 7;
        match &mut duplicate.payload {
            ControlPayload::Global { version, .. }
            | ControlPayload::Table { version, .. }
            | ControlPayload::Size { version, .. } => *version += 1,
            ControlPayload::Cut(c) => c.application_commits += 1,
            ControlPayload::Floors(f) => f.next_object_id += 1,
            ControlPayload::CaptureContract(_) => unreachable!("fixture has no capture contract"),
            #[cfg(feature = "transaction-address-offset")]
            ControlPayload::ChainMember(_) => unreachable!("fixture has no chain member"),
            #[cfg(feature = "transaction-address-offset")]
            ControlPayload::ChainMember(_) => unreachable!("fixture has no chain member payloads"),
            _ => {}
        }
        let mut acc = accumulate(core::mem::take(&mut records));
        assert!(acc.push(duplicate).is_err());
        assert!(acc.finish().is_err());
    }
    // Distinct owner and table-element coordinates are distinct existing ABI keys.
    let mut acc = accumulate(carriers());
    acc.push(ControlCarrier {
        id: id(),
        ordinal: 7,
        payload: ControlPayload::Table {
            instance: Some(2),
            table: 3,
            element: 20,
            version: 4,
            roots: vec![],
        },
    })
    .unwrap();
    acc.push(ControlCarrier {
        id: id(),
        ordinal: 8,
        payload: ControlPayload::Global {
            instance: None,
            index: 7,
            version: 3,
            roots: vec![],
        },
    })
    .unwrap();
    assert!(acc.finish().is_ok());
}

#[test]
fn digest_covers_semantic_payloads_counts_and_all_envelope_identity() {
    let (seal, _) = accumulate(carriers()).finish().unwrap();
    for field in 0..6 {
        let mut records = carriers();
        match &mut records[field].payload {
            ControlPayload::Copy(b) => {
                let mut cert = GcCopyCertificate::decode(b).unwrap();
                cert.epoch += 1;
                *b = cert.encode().unwrap();
            }
            ControlPayload::Global { version, .. }
            | ControlPayload::Table { version, .. }
            | ControlPayload::Size { version, .. } => *version += 1,
            ControlPayload::Cut(c) => c.application_commits += 1,
            ControlPayload::Floors(f) => f.next_object_id += 1,
            ControlPayload::CaptureContract(_) => unreachable!("fixture has no capture contract"),
            ControlPayload::ChainMember(_) => unreachable!("fixture has no chain member payloads"),
            #[cfg(feature = "transaction-gc-offset-moving")]
            ControlPayload::Move(_)
            | ControlPayload::PhysicalRoot(_)
            | ControlPayload::MovingEpoch(_)
            | ControlPayload::TraceRebind(_) => unreachable!("fixture has no moving payloads"),
        }
        assert!(accumulate(records).verify(&seal).is_err());
    }
    for field in 0..6 {
        let mut bad = seal.clone();
        match field {
            0 => bad.id.nonce += 1,
            1 => bad.id.serial += 1,
            2 => bad.id.scope.region += 1,
            3 => {
                bad.counts[0] -= 1;
                bad.counts[1] += 1;
            }
            4 => {
                bad.total += 1;
                bad.counts[0] += 1;
            }
            _ => bad.digest[0] ^= 1,
        }
        assert!(accumulate(carriers()).verify(&bad).is_err());
    }
}

#[test]
fn lengths_checked_before_count_directed_allocation_and_unknown_schema_rejected() {
    for carrier in carriers() {
        let bytes = carrier.encode().unwrap();
        for n in 0..bytes.len() {
            assert!(ControlCarrier::decode(&bytes[..n]).is_err(), "prefix {n}");
        }
        for at in [0, 7, 8, 60] {
            let mut bad = bytes.clone();
            bad[at] ^= 0xff;
            assert!(ControlCarrier::decode(&bad).is_err(), "byte {at}");
        }
        let mut trailing = bytes;
        trailing.push(0);
        assert!(ControlCarrier::decode(&trailing).is_err());
    }
    let mut roots = carriers()[2].encode().unwrap();
    roots[CARRIER_BYTES + 12..CARRIER_BYTES + 16].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(ControlCarrier::decode(&roots).is_err());
    let mut unknown = carriers()[0].encode().unwrap();
    unknown[56..60].copy_from_slice(&99u32.to_le_bytes());
    assert!(ControlCarrier::decode(&unknown).is_err());
    let (e, _) = accumulate(carriers()).finish().unwrap();
    let bytes = e.encode().unwrap();
    for n in 0..bytes.len() {
        assert!(ControlEnvelope::decode(&bytes[..n]).is_err());
    }
    let mut bad = bytes;
    bad[..8].copy_from_slice(b"GCSL9999");
    assert!(ControlEnvelope::decode(&bad).is_err());
}

#[test]
fn selected_certificate_shape_rejects_other_mode_and_legacy_conversion() {
    let mut c = GcCopyCertificate::decode(&certificate()).unwrap();
    c.replacement = if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        GcObjectRecordRef {
            chunk: 20,
            block: 20,
            ..c.expected
        }
    } else {
        c.expected
    };
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        assert!(c.encode().is_err());
    } else {
        // Object-table builds have both proof kinds: an unchanged record at
        // its ordinary publication is a GCIP1 witness, tagged as one. The
        // same identity under the copy tag (below) is still rejected.
        assert_eq!(&c.encode().unwrap()[..5], b"GCIP1");
    }
    let mut same = certificate();
    same[200..264].copy_from_slice(&c.replacement.encode());
    assert!(
        ControlCarrier {
            id: id(),
            ordinal: 1,
            payload: ControlPayload::Copy(same)
        }
        .encode()
        .is_err()
    );
    let mut legacy = certificate();
    legacy[..5].copy_from_slice(b"GCRL1");
    assert!(
        ControlCarrier {
            id: id(),
            ordinal: 1,
            payload: ControlPayload::Copy(legacy)
        }
        .encode()
        .is_err()
    );
}

#[test]
fn all_resume_modes_round_trip_but_invalid_required_tail_is_not_empty() {
    let base = cut();
    let resumes = [
        base.resume,
        ControlResume::RetiredThroughBlock {
            first_retained: ControlLogPosition {
                block: 20,
                generation: 4,
                sequence: 4,
                entry: 0,
            },
        },
        ControlResume::FullyRetiredEmpty {
            next_log_sequence: 4,
        },
    ];
    for resume in resumes {
        let c = ControlCarrier {
            id: id(),
            ordinal: 1,
            payload: ControlPayload::Cut(ControlCut {
                resume,
                ..base.clone()
            }),
        };
        assert_eq!(ControlCarrier::decode(&c.encode().unwrap()).unwrap(), c);
    }
    for resume in [
        ControlResume::RetainedBoundary(ControlLogPosition {
            entry: 3,
            ..base.closed
        }),
        ControlResume::RetiredThroughBlock {
            first_retained: ControlLogPosition {
                sequence: 5,
                entry: 0,
                ..base.closed
            },
        },
        ControlResume::RetiredThroughBlock {
            first_retained: ControlLogPosition {
                sequence: 4,
                entry: 1,
                ..base.closed
            },
        },
        ControlResume::FullyRetiredEmpty {
            next_log_sequence: 3,
        },
    ] {
        assert!(
            ControlCarrier {
                id: id(),
                ordinal: 1,
                payload: ControlPayload::Cut(ControlCut {
                    resume,
                    ..base.clone()
                })
            }
            .encode()
            .is_err()
        );
    }
    let mut bytes = ControlCarrier {
        id: id(),
        ordinal: 1,
        payload: ControlPayload::Cut(base.clone()),
    }
    .encode()
    .unwrap();
    bytes[CARRIER_BYTES + 60..CARRIER_BYTES + 64].copy_from_slice(&99u32.to_le_bytes());
    assert!(ControlCarrier::decode(&bytes).is_err());
    let mut genesis = base;
    genesis.closed.entry = 0;
    genesis.resume = ControlResume::RetainedBoundary(genesis.closed);
    assert!(genesis.validate().is_err());
}

#[test]
fn no_64k_limit_and_root_abi_is_checked() {
    let c = ControlCarrier {
        id: id(),
        ordinal: 1,
        payload: ControlPayload::Table {
            instance: Some(5),
            table: 7,
            element: 8,
            version: 9,
            roots: (0..10_000).collect(),
        },
    };
    let bytes = c.encode().unwrap();
    assert!(bytes.len() > 65536);
    assert_eq!(ControlCarrier::decode(&bytes).unwrap(), c);
    for payload in [
        ControlPayload::Table {
            instance: None,
            table: 1 << 12,
            element: 0,
            version: 1,
            roots: vec![],
        },
        ControlPayload::Table {
            instance: None,
            table: 0,
            element: 1 << 28,
            version: 1,
            roots: vec![],
        },
        ControlPayload::Global {
            instance: Some((1 << 20) - 1),
            index: 0,
            version: 1,
            roots: vec![],
        },
        ControlPayload::Global {
            instance: None,
            index: 0,
            version: 1,
            roots: vec![1, 2],
        },
        ControlPayload::Table {
            instance: None,
            table: 0,
            element: 0,
            version: 1,
            roots: vec![2, 2],
        },
    ] {
        assert!(
            ControlCarrier {
                id: id(),
                ordinal: 1,
                payload
            }
            .encode()
            .is_err()
        );
    }
}

#[test]
fn empty_resume_rejects_skipped_sequence_and_exhaustion_on_encode_and_decode() {
    let mut base = cut();
    base.closed.generation = 0; // Generation zero is a valid stored identity.
    base.resume = ControlResume::FullyRetiredEmpty {
        next_log_sequence: base.closed.sequence + 1,
    };
    let valid = ControlCarrier {
        id: id(),
        ordinal: 1,
        payload: ControlPayload::Cut(base.clone()),
    };
    let bytes = valid.encode().unwrap();
    assert_eq!(ControlCarrier::decode(&bytes).unwrap(), valid);
    // v3 cut: scope20 + stream4 + position16 + txid4 + commits8
    // + object floor4 + undo floor4 + resume tag4, then next log sequence.
    let next_at = CARRIER_BYTES + 64;
    assert_eq!(
        u32::from_le_bytes(bytes[next_at..next_at + 4].try_into().unwrap()),
        base.closed.sequence + 1,
    );
    let sequence_at = CARRIER_BYTES + 32;
    for next in [base.closed.sequence, base.closed.sequence + 2, u32::MAX] {
        let mut invalid = base.clone();
        invalid.resume = ControlResume::FullyRetiredEmpty {
            next_log_sequence: next,
        };
        assert!(
            ControlCarrier {
                id: id(),
                ordinal: 1,
                payload: ControlPayload::Cut(invalid)
            }
            .encode()
            .is_err()
        );
        let mut bad = bytes.clone();
        bad[next_at..next_at + 4].copy_from_slice(&next.to_le_bytes());
        assert!(ControlCarrier::decode(&bad).is_err());
    }
    base.closed.sequence = u32::MAX;
    base.resume = ControlResume::FullyRetiredEmpty {
        next_log_sequence: 0,
    };
    assert!(
        ControlCarrier {
            id: id(),
            ordinal: 1,
            payload: ControlPayload::Cut(base)
        }
        .encode()
        .is_err()
    );
    let mut overflow = bytes;
    overflow[sequence_at..sequence_at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    overflow[next_at..next_at + 4].fill(0);
    assert!(ControlCarrier::decode(&overflow).is_err());
}

fn capture_contract() -> CaptureContract {
    CaptureContract {
        regions: vec![id().scope],
        streams: vec![CapturedStream {
            scope: id().scope,
            stream: 17,
            state: CapturedStreamState::GenesisRetained {
                first_log: None,
                next_log_sequence: 0,
                next_object_data_sequence: 7,
                next_undo_data_sequence: 11,
            },
        }],
        dependencies: CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
    }
}
fn contract_carrier(contract: CaptureContract) -> ControlCarrier {
    ControlCarrier {
        id: id(),
        ordinal: 1,
        payload: ControlPayload::CaptureContract(contract),
    }
}

#[test]
fn capture_inventory_round_trips_all_states_and_distinct_data_floors() {
    let mut contract = capture_contract();
    for first_log in [
        None,
        Some(ControlLogPosition {
            block: 3,
            generation: 0,
            sequence: 0,
            entry: 0,
        }),
    ] {
        contract.streams[0].state = CapturedStreamState::GenesisRetained {
            first_log,
            next_log_sequence: u32::from(first_log.is_some()),
            next_object_data_sequence: 7,
            next_undo_data_sequence: 11,
        };
        let carrier = contract_carrier(contract.clone());
        assert_eq!(
            ControlCarrier::decode(&carrier.encode().unwrap()).unwrap(),
            carrier
        );
    }
    let mut closed = cut();
    closed.scope = id().scope;
    closed.stream = 17;
    contract.streams[0].state = CapturedStreamState::Closed(closed);
    let carrier = contract_carrier(contract);
    assert_eq!(
        ControlCarrier::decode(&carrier.encode().unwrap()).unwrap(),
        carrier
    );
}

#[test]
fn capture_inventory_rejects_duplicate_region_stream_and_unmapped_scope() {
    let base = capture_contract();
    for fault in 0..7 {
        let mut c = base.clone();
        match fault {
            0 => c.regions.clear(),
            1 => c.regions.push(c.regions[0]),
            2 => {
                let mut other = c.regions[0];
                other.incarnation_high += 1;
                c.regions.push(other);
            }
            3 => c.streams.push(c.streams[0].clone()),
            4 => c.streams[0].scope.incarnation_low += 1,
            5 => c.streams[0].stream |= 0x4000_0000,
            _ => {
                let mut closed = cut();
                closed.scope = id().scope;
                closed.stream = 18;
                c.streams[0].state = CapturedStreamState::Closed(closed);
            }
        }
        assert!(contract_carrier(c).encode().is_err(), "fault {fault}");
    }
}

#[test]
fn capture_genesis_never_encodes_nonzero_start_or_unallocated_skip() {
    for fault in 0..3 {
        let mut c = capture_contract();
        c.streams[0].state = CapturedStreamState::GenesisRetained {
            first_log: if fault == 0 {
                None
            } else {
                Some(ControlLogPosition {
                    block: 4,
                    generation: 0,
                    sequence: u32::from(fault == 1),
                    entry: u32::from(fault == 2),
                })
            },
            next_log_sequence: 1,
            next_object_data_sequence: 0,
            next_undo_data_sequence: 0,
        };
        assert!(contract_carrier(c).encode().is_err());
    }
}

#[test]
fn capture_contract_is_singleton_and_digest_binds_both_data_namespaces() {
    let carrier = contract_carrier(capture_contract());
    let mut acc = ControlBatchAccumulator::new(id()).unwrap();
    acc.push(carrier.clone()).unwrap();
    let (envelope, _) = acc.finish().unwrap();
    let mut expected_counts = [0; CONTROL_CLASS_COUNT];
    expected_counts[6] = 1;
    assert_eq!(envelope.counts, expected_counts);
    for object in [true, false] {
        let mut c = capture_contract();
        if let CapturedStreamState::GenesisRetained {
            next_object_data_sequence,
            next_undo_data_sequence,
            ..
        } = &mut c.streams[0].state
        {
            if object {
                *next_object_data_sequence += 1;
            } else {
                *next_undo_data_sequence += 1;
            }
        }
        let mut acc = ControlBatchAccumulator::new(id()).unwrap();
        acc.push(contract_carrier(c)).unwrap();
        assert!(acc.verify(&envelope).is_err());
    }
    let mut acc = ControlBatchAccumulator::new(id()).unwrap();
    acc.push(carrier.clone()).unwrap();
    let mut duplicate = carrier;
    duplicate.ordinal = 2;
    assert!(acc.push(duplicate).is_err());
}

#[test]
fn capture_decoder_checks_counts_frames_policy_and_tags_before_allocation() {
    let original = contract_carrier(capture_contract()).encode().unwrap();
    // Payload: policy, region count, region[20], stream count, stream frame len,
    // then scope[20], stream, state, optional-anchor tag, three floors.
    for (at, value) in [
        (0, u32::MAX), // v4 policies 0 and 1 are both valid
        (4, u32::MAX),
        (28, u32::MAX),
        (32, u32::MAX),
        (60, 99),
        (64, 99),
    ] {
        let mut bytes = original.clone();
        bytes[CARRIER_BYTES + at..CARRIER_BYTES + at + 4].copy_from_slice(&value.to_le_bytes());
        assert!(ControlCarrier::decode(&bytes).is_err(), "offset {at}");
    }
    for end in CARRIER_BYTES..original.len() {
        assert!(ControlCarrier::decode(&original[..end]).is_err());
    }
    let mut old = original;
    old[..8].copy_from_slice(b"GCCR0001");
    assert!(ControlCarrier::decode(&old).is_err());
    let (e, _) = ControlBatchAccumulator::new(id())
        .unwrap()
        .finish()
        .unwrap();
    let mut old = e.encode().unwrap();
    old[..8].copy_from_slice(b"GCSL0001");
    assert!(ControlEnvelope::decode(&old).is_err());
}

#[test]
fn contract_closure_requires_publisher_scope_and_exact_duplicate_cut() {
    let mut contract = capture_contract();
    let mut closed = cut();
    closed.scope = id().scope;
    closed.stream = contract.streams[0].stream;
    contract.streams[0].state = CapturedStreamState::Closed(closed.clone());
    for different in [false, true] {
        let mut acc = ControlBatchAccumulator::new(id()).unwrap();
        acc.push(contract_carrier(contract.clone())).unwrap();
        let mut standalone = closed.clone();
        if different {
            standalone.application_commits += 1;
        }
        acc.push(ControlCarrier {
            id: id(),
            ordinal: 2,
            payload: ControlPayload::Cut(standalone),
        })
        .unwrap();
        assert_eq!(acc.finish().is_err(), different);
    }
    let mut contract = capture_contract();
    contract.regions[0].incarnation_high += 1;
    contract.streams[0].scope = contract.regions[0];
    let mut acc = ControlBatchAccumulator::new(id()).unwrap();
    acc.push(contract_carrier(contract)).unwrap();
    assert!(acc.finish().is_err());
}

#[test]
fn every_closed_resume_binds_both_data_floors_in_wire_and_closure() {
    let base = cut();
    for resume in [
        base.resume,
        ControlResume::RetiredThroughBlock {
            first_retained: ControlLogPosition {
                block: 8,
                generation: 0,
                sequence: base.closed.sequence + 1,
                entry: 0,
            },
        },
        ControlResume::FullyRetiredEmpty {
            next_log_sequence: base.closed.sequence + 1,
        },
    ] {
        let closed = ControlCut {
            resume,
            ..base.clone()
        };
        let carrier = ControlCarrier {
            id: id(),
            ordinal: 1,
            payload: ControlPayload::Cut(closed.clone()),
        };
        let bytes = carrier.encode().unwrap();
        assert_eq!(ControlCarrier::decode(&bytes).unwrap(), carrier);
        let mut acc = ControlBatchAccumulator::new(id()).unwrap();
        acc.push(carrier.clone()).unwrap();
        let (seal, _) = acc.finish().unwrap();
        for object in [false, true] {
            let mut changed = closed.clone();
            if object {
                changed.next_object_data_sequence += 1;
            } else {
                changed.next_undo_data_sequence += 1;
            }
            let changed = ControlCarrier {
                payload: ControlPayload::Cut(changed),
                ..carrier.clone()
            };
            assert_ne!(changed.encode().unwrap(), bytes);
            let mut acc = ControlBatchAccumulator::new(id()).unwrap();
            acc.push(changed).unwrap();
            assert!(acc.verify(&seal).is_err());
        }
        // Remove the undo floor while keeping the outer framing self-consistent.
        let mut missing = bytes.clone();
        missing.drain(CARRIER_BYTES + 56..CARRIER_BYTES + 60);
        let len = missing.len() as u32;
        missing[8..12].copy_from_slice(&len.to_le_bytes());
        missing[60..64].copy_from_slice(&(len - CARRIER_BYTES as u32).to_le_bytes());
        assert!(ControlCarrier::decode(&missing).is_err());
        for magic in [b"GCCR0001", b"GCCR0002"] {
            let mut old = bytes.clone();
            old[..8].copy_from_slice(magic);
            assert!(ControlCarrier::decode(&old).is_err());
        }
        for magic in [b"GCSL0001", b"GCSL0002"] {
            let mut old = seal.encode().unwrap();
            old[..8].copy_from_slice(magic);
            assert!(ControlEnvelope::decode(&old).is_err());
        }
    }
}

#[test]
fn selected_format_rejects_v3_envelopes_and_carriers_without_fallback() {
    let mut c = carriers()[0].encode().unwrap();
    let expected_carrier = if <crate::runtime::transaction::SelectedAddressing as crate::runtime::transaction::Addressing>::GC_MOVING_EPOCH {
        b"GCCR0009"
    } else if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        b"GCCR0008"
    } else {
        b"GCCR0004"
    };
    assert_eq!(&c[..8], expected_carrier);
    c[..8].copy_from_slice(b"GCCR0003");
    assert!(ControlCarrier::decode(&c).is_err());
    let (e, _) = accumulate(carriers()).finish().unwrap();
    let mut bytes = e.encode().unwrap();
    let expected_seal = if <crate::runtime::transaction::SelectedAddressing as crate::runtime::transaction::Addressing>::GC_MOVING_EPOCH {
        b"GCSL0009"
    } else if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        b"GCSL0008"
    } else {
        b"GCSL0004"
    };
    assert_eq!(&bytes[..8], expected_seal);
    bytes[..8].copy_from_slice(b"GCSL0003");
    assert!(ControlEnvelope::decode(&bytes).is_err());
}

#[test]
fn v4_endpoint_roundtrip_lengths_and_strict_shape() {
    let endpoint = CapturedEndpoint {
        last_log: Some(ControlLogPosition {
            block: 7,
            generation: 0,
            sequence: 2,
            entry: 0,
        }),
        next_log_sequence: 3,
        next_object_data_sequence: 9,
        next_undo_data_sequence: 11,
        application_commits: 0,
        next_txid: 4,
    };
    let mut variants = vec![CapturedStreamState::Abandoned(AbandonedStream {
        endpoint: endpoint.clone(),
        last_committed: None,
    })];
    for replacement in [
        MaintenanceReplacement::Pgc { through_epoch: 4 },
        MaintenanceReplacement::PreviousControl,
        MaintenanceReplacement::PreviousCarriers,
    ] {
        for resume in [
            MaintenanceResume::EmptyFrontier,
            MaintenanceResume::RequiredTail(ControlLogPosition {
                block: 8,
                generation: 0,
                sequence: 3,
                entry: 0,
            }),
        ] {
            variants.push(CapturedStreamState::SupersededPrefix(MaintenancePrefix {
                endpoint: endpoint.clone(),
                resume,
                replacement,
            }));
        }
    }
    for state in variants {
        let stream = match &state {
            CapturedStreamState::Abandoned(_) => 7,
            CapturedStreamState::SupersededPrefix(p) => match p.replacement {
                MaintenanceReplacement::Pgc { .. } => super::super::gc_pages::PAGED_GC_STREAM,
                MaintenanceReplacement::PreviousControl => {
                    crate::runtime::vm::block_region::GC_CONTROL_STREAM
                }
                MaintenanceReplacement::PreviousCarriers => {
                    crate::runtime::vm::block_region::GC_CARRIER_STREAM
                }
            },
            _ => unreachable!(),
        };
        let value = CapturedStream {
            scope: ControlScope {
                incarnation_high: 1,
                incarnation_low: 2,
                region: 0,
            },
            stream,
            state,
        };
        value.validate().unwrap();
        let mut bytes = Vec::new();
        value.encode(&mut bytes);
        assert_eq!(bytes.len(), value.encoded_len());
        let mut r = Reader::new(&bytes);
        assert_eq!(CapturedStream::decode(&mut r).unwrap(), value);
        r.end().unwrap();
        for n in 0..bytes.len() {
            assert!(CapturedStream::decode(&mut Reader::new(&bytes[..n])).is_err());
        }
    }
    let mut bad = endpoint.clone();
    bad.next_log_sequence = 4;
    assert!(bad.validate().is_err());
    let mut bad = endpoint;
    bad.next_txid = 0;
    assert!(bad.validate().is_err());
}

#[test]
fn carrier_groups_preserve_frames_and_reject_partial_or_ambiguous_tails() {
    let one = ControlCarrier {
        id: id(),
        ordinal: 1,
        payload: ControlPayload::Global {
            instance: Some(1),
            index: 0,
            version: 1,
            roots: vec![42],
        },
    };
    let mut two = one.clone();
    two.ordinal = 2;
    two.payload = ControlPayload::Global {
        instance: Some(1),
        index: 1,
        version: 2,
        roots: vec![],
    };
    let first = one.encode().unwrap();
    let mut group = first.clone();
    group.extend(two.encode().unwrap());
    assert_eq!(
        ControlCarrier::decode_group(&group).unwrap(),
        vec![one.clone(), two.clone()]
    );
    assert_eq!(
        ControlCarrier::decode_group(&first).unwrap(),
        vec![one.clone()]
    );
    assert!(ControlCarrier::decode_group(&[]).is_err());
    for end in 1..group.len() {
        if end != first.len() {
            assert!(
                ControlCarrier::decode_group(&group[..end]).is_err(),
                "cut {end}"
            );
        }
    }
    // A valid frame boundary is a valid smaller group, never a closed batch.
    let mut batch = ControlBatchAccumulator::new(id()).unwrap();
    batch.push(one.clone()).unwrap();
    batch.push(two.clone()).unwrap();
    let (seal, _) = batch.finish().unwrap();
    let mut incomplete = ControlBatchAccumulator::new(id()).unwrap();
    incomplete.push(one.clone()).unwrap();
    assert!(incomplete.verify(&seal).is_err());
    for fault in 0..6 {
        let mut bad = two.clone();
        match fault {
            0 => bad.id.nonce += 1,
            1 => bad.id.scope.region += 1,
            2 => bad.ordinal = 1,
            3 => bad.ordinal = 3,
            4 => bad.id.serial += 1,
            _ => bad.id.scope.incarnation_low += 1,
        }
        let mut encoded = first.clone();
        encoded.extend(bad.encode().unwrap());
        assert!(
            ControlCarrier::decode_group(&encoded).is_err(),
            "fault {fault}"
        );
    }
    for size in [0u32, 12, u32::MAX] {
        let mut bad = group.clone();
        bad[first.len() + 8..first.len() + 12].copy_from_slice(&size.to_le_bytes());
        assert!(ControlCarrier::decode_group(&bad).is_err());
    }
    group.push(0);
    assert!(ControlCarrier::decode_group(&group).is_err());
    let mut max = one;
    max.ordinal = u64::MAX;
    let mut overflow = max.encode().unwrap();
    overflow.extend(two.encode().unwrap());
    assert!(ControlCarrier::decode_group(&overflow).is_err());
}
