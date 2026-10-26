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
        region: 9,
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
        replacement: GcObjectRecordRef {
            chunk: 20,
            block: 20,
            ..initial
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
        resume: ControlResume::RetainedBoundary(closed),
    }
}
fn floors() -> ControlFloors {
    ControlFloors {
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
    assert_eq!(e.counts, [1; 6]);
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
    // Python hashlib over the specified little-endian envelope (digest zeroed).
    assert_eq!(
        e.digest,
        [
            0xf5, 0x7e, 0x44, 0x35, 0x4e, 0x5a, 0x66, 0x8a, 0xdc, 0x53, 0x76, 0xf4, 0xff, 0x22,
            0x36, 0x4d, 0xe6, 0x44, 0x19, 0xc6, 0xa4, 0x50, 0xbc, 0x50, 0xea, 0xbc, 0x52, 0x1b,
            0x9a, 0x04, 0x09, 0xed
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
    bad[7] = b'2';
    assert!(ControlEnvelope::decode(&bad).is_err());
}

#[test]
fn genuine_certificate_shape_only_no_same_address_or_legacy_conversion() {
    let mut c = GcCopyCertificate::decode(&certificate()).unwrap();
    c.replacement = c.expected;
    assert!(c.encode().is_err());
    let mut same = certificate();
    same[200..264].copy_from_slice(&certificate()[136..200]);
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
    legacy[4] = b'1';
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
            next_data_sequence: 7,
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
            next_data_sequence: 7,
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
    bytes[CARRIER_BYTES + 52..CARRIER_BYTES + 56].copy_from_slice(&99u32.to_le_bytes());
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
        next_data_sequence: 7,
    };
    let valid = ControlCarrier {
        id: id(),
        ordinal: 1,
        payload: ControlPayload::Cut(base.clone()),
    };
    let bytes = valid.encode().unwrap();
    assert_eq!(ControlCarrier::decode(&bytes).unwrap(), valid);
    let next_at = CARRIER_BYTES + 56;
    let sequence_at = CARRIER_BYTES + 32;
    for next in [base.closed.sequence, base.closed.sequence + 2, u32::MAX] {
        let mut invalid = base.clone();
        invalid.resume = ControlResume::FullyRetiredEmpty {
            next_log_sequence: next,
            next_data_sequence: 7,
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
        next_data_sequence: 7,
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
