use super::*;

fn id() -> ControlBatchId {
    ControlBatchId {
        scope: ControlScope {
            incarnation_high: 1,
            incarnation_low: 2,
            region: 0,
        },
        serial: 3,
        nonce: 4,
    }
}
fn records(roots: usize, regions: usize) -> Vec<ControlCarrier> {
    let scopes = (0..regions)
        .map(|region| ControlScope {
            region: region as u32,
            ..id().scope
        })
        .collect::<Vec<_>>();
    let streams = scopes
        .iter()
        .map(|scope| CapturedStream {
            scope: *scope,
            stream: 1,
            state: CapturedStreamState::GenesisRetained {
                first_log: None,
                next_log_sequence: 0,
                next_object_data_sequence: 0,
                next_undo_data_sequence: 0,
            },
        })
        .collect();
    vec![
        ControlCarrier {
            id: id(),
            ordinal: 1,
            payload: ControlPayload::Table {
                instance: None,
                table: 2,
                element: 3,
                version: 4,
                roots: (0..roots as u64).collect(),
            },
        },
        ControlCarrier {
            id: id(),
            ordinal: 2,
            payload: ControlPayload::CaptureContract(CaptureContract {
                regions: scopes,
                streams,
                dependencies: CaptureDependencyPolicy::RetainImmutableLayouts,
            }),
        },
        ControlCarrier {
            id: id(),
            ordinal: 3,
            payload: ControlPayload::Size {
                instance: Some(1),
                memory: 2,
                version: 3,
                pages: 4,
            },
        },
    ]
}
fn decode(record: &ControlCarrier) -> DecodedCarrier {
    let bytes = record.encode().unwrap();
    let mut cursor = CarrierDecodeCursor::new();
    let mut units = 1;
    while !cursor.step(&bytes).unwrap() {
        units += 1;
    }
    match &record.payload {
        ControlPayload::Table { roots, .. } => assert!(units >= roots.len()),
        ControlPayload::CaptureContract(contract) => {
            assert!(units >= contract.regions.len() + contract.streams.len())
        }
        #[cfg(feature = "transaction-gc-offset-moving")]
        ControlPayload::Moving(moving::MovingControl::PhysicalRoot(root)) => {
            assert!(units >= root.slots.len())
        }
        _ => {}
    }
    cursor.finish().unwrap()
}

#[test]
fn staged_carrier_vectors_and_canonical_pieces_match_existing_codec() {
    for record in records(4096, 512) {
        let expected = record.encode().unwrap();
        let decoded = decode(&record);
        assert_eq!(decoded.carrier, record);
        let mut encoder = CanonicalCarrier {
            decoded,
            phase: 0,
            at: 0,
        };
        let mut actual = Vec::new();
        let mut pieces = 0;
        while let Some(piece) = encoder.piece().unwrap() {
            assert!(piece.len() <= 528);
            actual.extend_from_slice(&piece);
            pieces += 1;
        }
        assert_eq!(actual, expected);
        if matches!(record.payload, ControlPayload::Table { .. }) {
            assert!(pieces > 4096);
        }
        if matches!(record.payload, ControlPayload::CaptureContract(_)) {
            assert!(pieces > 1024);
        }
    }
}

#[test]
fn staged_batch_digest_and_order_match_synchronous_closure_at_tiny_budgets() {
    let records = records(1024, 64);
    let mut oracle = ControlBatchAccumulator::new(id()).unwrap();
    for record in &records {
        oracle.push(record.clone()).unwrap();
    }
    let expected = oracle.finish().unwrap().0;
    for bytes in [1, 56, 1024 * 1024] {
        let mut verifier = CarrierBatchVerifier::new(expected.clone()).unwrap();
        for record in records.iter().rev() {
            verifier.push(decode(record)).unwrap();
        }
        assert!(
            verifier.step(ReadBudget { bytes: 0, work: 0 }).unwrap()
                == SourcePreparation::default()
        );
        loop {
            let progress = verifier.step(ReadBudget { bytes, work: 3 }).unwrap();
            assert!(progress.bytes <= bytes && progress.work <= 3);
            if progress.done {
                break;
            }
            assert!(progress.work > 0);
        }
        assert_eq!(verifier.finish().unwrap(), records);
    }
}

#[test]
fn staged_carrier_decoder_retains_existing_variable_payload_rejections() {
    let record = records(3, 3).remove(0);
    for fault in 0..5 {
        let mut bytes = record.encode().unwrap();
        match fault {
            0 => bytes[80..88].copy_from_slice(&(1u64 << 60).to_le_bytes()),
            1 => bytes[88..96].copy_from_slice(&0u64.to_le_bytes()),
            2 => bytes[96..104].copy_from_slice(&1u64.to_le_bytes()),
            3 => bytes[76..80].copy_from_slice(&4u32.to_le_bytes()),
            _ => bytes.push(0),
        }
        let mut cursor = CarrierDecodeCursor::new();
        while matches!(cursor.step(&bytes), Ok(false)) {}
        assert!(cursor.finish().is_err());
        assert!(ControlCarrier::decode(&bytes).is_err());
        assert!(ControlPayload::decode(ControlClass::Table, &bytes[64..]).is_err());
    }
}

#[test]
fn staged_batch_rejects_holes_duplicate_keys_and_bad_digest_without_result() {
    let records = records(3, 1);
    let mut oracle = ControlBatchAccumulator::new(id()).unwrap();
    for record in &records {
        oracle.push(record.clone()).unwrap();
    }
    let expected = oracle.finish().unwrap().0;
    let mut duplicate = CarrierBatchVerifier::new(expected.clone()).unwrap();
    duplicate.push(decode(&records[0])).unwrap();
    let mut alias = records[0].clone();
    alias.ordinal = 4;
    assert!(duplicate.push(decode(&alias)).is_err());
    assert!(duplicate.finish().is_err());
    for hole in [false, true] {
        let mut expected = expected.clone();
        if !hole {
            expected.digest[0] ^= 1;
        }
        let mut verifier = CarrierBatchVerifier::new(expected).unwrap();
        for record in records.iter().skip(usize::from(hole)) {
            verifier.push(decode(record)).unwrap();
        }
        loop {
            match verifier.step(ReadBudget { bytes: 56, work: 1 }) {
                Ok(p) => assert!(!p.done),
                Err(_) => break,
            }
        }
        assert!(verifier.finish().is_err());
    }
}

#[test]
fn staged_contract_decode_preserves_region_stream_and_membership_checks() {
    let record = records(1, 3).remove(1);
    for fault in 0..4 {
        let mut record = record.clone();
        let ControlPayload::CaptureContract(contract) = &mut record.payload else {
            unreachable!()
        };
        // Assemble invalid wire with existing encoder primitives, bypassing
        // only caller-built validation to exercise both independent decoders.
        match fault {
            0 => contract.regions[1] = contract.regions[0],
            1 => contract.streams[1] = contract.streams[0].clone(),
            2 => contract.streams[0].scope.incarnation_high += 1,
            _ => contract.streams[0].stream = u32::MAX,
        }
        let mut payload = Vec::new();
        contract.encode(&mut payload);
        let len = CARRIER_BYTES + payload.len();
        let mut wire = frame(CARRIER_MAGIC, len, record.id).unwrap();
        put64(&mut wire, record.ordinal);
        put32(&mut wire, ControlClass::CaptureContract.wire());
        put32(&mut wire, payload.len() as u32);
        wire.extend_from_slice(&payload);
        let mut cursor = CarrierDecodeCursor::new();
        while matches!(cursor.step(&wire), Ok(false)) {}
        assert!(cursor.finish().is_err(), "fault {fault}");
        assert!(ControlCarrier::decode(&wire).is_err(), "fault {fault}");
    }
}

#[test]
fn staged_closure_checks_contract_publisher_and_exact_standalone_cut() {
    let cut = ControlCut {
        scope: id().scope,
        stream: 1,
        closed: ControlLogPosition {
            block: 4,
            generation: 1,
            sequence: 0,
            entry: 1,
        },
        final_txid: 1,
        application_commits: 1,
        next_object_data_sequence: 1,
        next_undo_data_sequence: 0,
        resume: ControlResume::FullyRetiredEmpty {
            next_log_sequence: 1,
        },
    };
    let mut records = records(1, 1);
    let ControlPayload::CaptureContract(contract) = &mut records[1].payload else {
        unreachable!()
    };
    contract.streams[0].state = CapturedStreamState::Closed(cut.clone());
    records.push(ControlCarrier {
        id: id(),
        ordinal: 4,
        payload: ControlPayload::Cut(cut),
    });
    let mut batch = ControlBatchAccumulator::new(id()).unwrap();
    for record in &records {
        batch.push(record.clone()).unwrap();
    }
    let expected = batch.finish().unwrap().0;
    let mut valid = CarrierBatchVerifier::new(expected.clone()).unwrap();
    for record in &records {
        valid.push(decode(record)).unwrap();
    }
    while !valid.step(ReadBudget { bytes: 1, work: 1 }).unwrap().done {}
    assert_eq!(valid.finish().unwrap(), records);
    let mut missing = records.clone();
    let ControlPayload::CaptureContract(contract) = &mut missing[1].payload else {
        unreachable!()
    };
    contract.regions[0].incarnation_low += 1;
    contract.streams[0].scope = contract.regions[0];
    let CapturedStreamState::Closed(cut) = &mut contract.streams[0].state else {
        unreachable!()
    };
    cut.scope = contract.regions[0];
    let mut invalid_publisher = CarrierBatchVerifier::new(expected.clone()).unwrap();
    for record in &missing {
        invalid_publisher.push(decode(record)).unwrap();
    }
    loop {
        match invalid_publisher.step(ReadBudget { bytes: 56, work: 1 }) {
            Ok(p) => assert!(!p.done),
            Err(_) => break,
        }
    }
    assert!(invalid_publisher.finish().is_err());
    let ControlPayload::Cut(cut) = &mut records[3].payload else {
        unreachable!()
    };
    cut.application_commits += 1;
    let mut invalid = CarrierBatchVerifier::new(expected).unwrap();
    for record in &records {
        invalid.push(decode(record)).unwrap();
    }
    loop {
        match invalid.step(ReadBudget { bytes: 56, work: 1 }) {
            Ok(p) => assert!(!p.done),
            Err(_) => break,
        }
    }
    assert!(invalid.finish().is_err());
}

#[cfg(feature = "transaction-gc-offset-moving")]
#[test]
fn staged_moving_root_slots_match_codec_and_reject_bad_late_slot() {
    use crate::runtime::transaction::persist::direct_move::DirectMoveRoot;
    let record = ControlCarrier {
        id: id(),
        ordinal: 1,
        payload: ControlPayload::physical_root(DirectMoveRoot {
            key: PersistentRootKey::TableElement(TableElementKey {
                instance: None,
                table_index: 0,
                element_index: 1,
            }),
            version: 2,
            slots: vec![[0; 16]; 8192],
        }),
    };
    let expected = record.encode().unwrap();
    let decoded = decode(&record);
    let mut encoder = CanonicalCarrier {
        decoded,
        phase: 0,
        at: 0,
    };
    let mut actual = Vec::new();
    while let Some(piece) = encoder.piece().unwrap() {
        actual.extend_from_slice(&piece);
    }
    assert_eq!(actual, expected);
    let mut corrupt = expected;
    let end = corrupt.len();
    corrupt[end - 16..].fill(0xff);
    let mut cursor = CarrierDecodeCursor::new();
    while matches!(cursor.step(&corrupt), Ok(false)) {}
    assert!(cursor.finish().is_err());
    assert!(ControlCarrier::decode(&corrupt).is_err());
}
