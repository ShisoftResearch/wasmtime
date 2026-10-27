use super::super::gc_control::ControlPayload;
use super::*;
use crate::runtime::vm::TxLogEntry;

fn frontiers() -> ControlAllocationFrontiers {
    ControlAllocationFrontiers {
        scope: ControlScope {
            incarnation_high: 11,
            incarnation_low: 22,
            region: 3,
        },
        next_control_serial: u64::from(u32::MAX) + 101,
        next_attempt_nonce: u64::from(u32::MAX) + 303,
        next_control_txid: 17,
        next_carrier_txid: 29,
    }
}
fn batch(
    f: &ControlAllocationFrontiers,
    payloads: Vec<ControlPayload>,
) -> (ControlEnvelope, Vec<ControlCarrier>) {
    let id = ControlBatchId {
        scope: f.scope,
        serial: f.next_control_serial,
        nonce: f.next_attempt_nonce,
    };
    let mut batch = ControlBatchAccumulator::new(id).unwrap();
    for (index, payload) in payloads.into_iter().enumerate() {
        batch
            .push(ControlCarrier {
                id,
                ordinal: index as u64 + 1,
                payload,
            })
            .unwrap();
    }
    batch.finish().unwrap()
}
fn payloads() -> Vec<ControlPayload> {
    vec![
        ControlPayload::Global {
            instance: Some(1),
            index: 2,
            version: 7,
            roots: vec![42],
        },
        ControlPayload::Table {
            instance: Some(1),
            table: 3,
            element: 4,
            version: 8,
            roots: vec![],
        },
        ControlPayload::Size {
            instance: Some(1),
            memory: 0,
            version: 9,
            pages: 16,
        },
    ]
}
// Codec-only LP intent fixture: these zero addresses never become a publication
// receipt, ordinary-origin proof, or persisted transaction.
fn decode(record: &ControlPlannedRecord) -> RecoveredGcRecord {
    let lp = record.lp_metadata();
    let mut entry = TxLogEntry::new(lp.logical_id(), lp.version(), lp.tx_meta(), 0, 0);
    entry.set_role(lp.role());
    entry.seal_crc32();
    RecoveredGcRecord::decode_record(record.encoded_data(), record.stream(), entry).unwrap()
}
#[test]
fn plan_encodes_exact_ordered_gc_records_and_singleton_lp_intents_seal_last() {
    let f = frontiers();
    let (envelope, carriers) = batch(&f, payloads());
    let plan = ControlPublicationPlan::new(envelope.clone(), carriers.clone(), &f).unwrap();
    assert_eq!(plan.id(), envelope.id);
    assert_eq!(plan.envelope(), &envelope);
    assert_eq!(plan.records().len(), carriers.len() + 1);
    for (index, record) in plan.records().iter().enumerate() {
        assert_eq!(record.scope(), f.scope);
        assert_eq!(record.lp_metadata().role(), TxLogEntryRole::Gc);
        assert_eq!(record.lp_metadata().tx_meta(), (record.txid() << 1) | 1);
        assert_eq!(record.lp_metadata().version(), record.txid());
        let decoded = decode(record);
        assert_eq!(
            (decoded.epoch, decoded.sequence, decoded.txid),
            (record.epoch(), record.sequence(), record.txid())
        );
        assert_eq!(record.encoded_data().len(), decoded.payload.len() + 40);
        if let Some(carrier) = carriers.get(index) {
            assert_eq!(record.kind(), ControlRecordKind::Carrier);
            assert_eq!(record.stream(), GC_CARRIER_STREAM);
            assert_eq!(record.data_stream(), 0x4000_0000 | GC_CARRIER_STREAM);
            assert_eq!(record.txid(), f.next_carrier_txid + index as u32);
            assert_eq!(record.epoch(), f.next_attempt_nonce);
            assert_eq!(record.sequence(), index as u64 + 1);
            assert_eq!(decoded.payload, carrier.encode().unwrap());
        } else {
            assert_eq!(record.kind(), ControlRecordKind::Seal);
            assert_eq!(record.stream(), GC_CONTROL_STREAM);
            assert_eq!(record.txid(), f.next_control_txid);
            assert_eq!(
                (record.epoch(), record.sequence()),
                (f.next_control_serial, f.next_control_serial)
            );
            assert_eq!(decoded.payload, envelope.encode().unwrap());
            assert_eq!(
                record.encoded_data().len(),
                ControlEnvelope::ENCODED_LEN + 40
            );
        }
    }
    assert_eq!(
        plan.total_data_bytes(),
        plan.records()
            .iter()
            .map(|r| r.encoded_data().len() as u64)
            .sum::<u64>()
    );
}
#[test]
fn plan_rejects_changed_digest_counts_missing_duplicate_and_foreign_carriers() {
    let f = frontiers();
    let (envelope, carriers) = batch(&f, payloads());
    for fault in 0..6 {
        let mut e = envelope.clone();
        let mut c = carriers.clone();
        match fault {
            0 => e.digest[0] ^= 1,
            1 => e.counts.swap(0, 1),
            2 => {
                c.pop();
            }
            3 => c[1] = c[0].clone(),
            4 => c[0].id.scope.region += 1,
            _ => c[0].ordinal += 20,
        }
        assert!(
            ControlPublicationPlan::new(e, c, &f).is_err(),
            "fault {fault}"
        );
    }
}
#[test]
fn plan_rejects_scope_serial_nonce_and_invalid_transaction_frontiers_without_mutation() {
    let f = frontiers();
    let (e, c) = batch(&f, payloads());
    for fault in 0..7 {
        let mut bad = f;
        match fault {
            0 => bad.scope.region += 1,
            1 => bad.next_control_serial += 1,
            2 => bad.next_attempt_nonce += 1,
            3 => bad.next_control_txid = 0,
            4 => bad.next_carrier_txid = 0,
            5 => bad.next_control_txid = 1 << 31,
            _ => bad.next_carrier_txid = 1 << 31,
        }
        let before = bad;
        assert!(ControlPublicationPlan::new(e.clone(), c.clone(), &bad).is_err());
        assert_eq!(bad, before);
    }
}
#[test]
fn carrier_transaction_range_checks_last_used_id_and_does_not_wrap() {
    let mut f = frontiers();
    f.next_carrier_txid = (u32::MAX >> 1) - 1;
    let (e, c) = batch(&f, payloads());
    assert!(ControlPublicationPlan::new(e, c, &f).is_err());
    f.next_carrier_txid = u32::MAX >> 1;
    f.next_control_txid = u32::MAX >> 1;
    let (e, c) = batch(&f, vec![payloads().remove(0)]);
    let plan = ControlPublicationPlan::new(e, c, &f).unwrap();
    assert!(
        plan.records()
            .iter()
            .all(|r| r.lp_metadata().tx_meta() == u32::MAX)
    );
    // This is the last representable attempt, not a reusable next frontier.
}
#[test]
fn plan_canonicalizes_finished_carrier_order_without_changing_closure_bytes() {
    let f = frontiers();
    let (e, mut c) = batch(&f, payloads());
    c.reverse();
    let plan = ControlPublicationPlan::new(e.clone(), c, &f).unwrap();
    assert_eq!(plan.records()[0].sequence(), 1);
    assert_eq!(plan.records()[2].sequence(), 3);
    assert_eq!(
        decode(plan.records().last().unwrap()).payload,
        e.encode().unwrap()
    );
}
#[test]
fn structurally_empty_plan_is_not_semantic_capture_authority() {
    let f = frontiers();
    let (e, c) = batch(&f, vec![]);
    let plan = ControlPublicationPlan::new(e, c, &f).unwrap();
    assert_eq!(plan.records().len(), 1);
    assert_eq!(plan.records()[0].kind(), ControlRecordKind::Seal);
    // No capture contract or scope floors were provided. This plan still cannot
    // reserve, publish, construct a semantic witness, or authorize retirement.
}
#[test]
fn plan_uses_u32_record_framing_without_gc_page_size_cap() {
    let f = frontiers();
    let (e, c) = batch(
        &f,
        vec![ControlPayload::Table {
            instance: None,
            table: 0,
            element: 0,
            version: 1,
            roots: (0..9000).collect(),
        }],
    );
    let expected = c[0].encode().unwrap();
    let plan = ControlPublicationPlan::new(e, c, &f).unwrap();
    assert!(plan.records()[0].encoded_data().len() > 64 * 1024);
    assert_eq!(decode(&plan.records()[0]).payload, expected);
}
#[test]
fn no_semantic_replacement_or_empty_binding_is_invented_by_encoding() {
    let f = frontiers();
    let original = payloads();
    let (e, c) = batch(&f, original.clone());
    let plan = ControlPublicationPlan::new(e, c, &f).unwrap();
    let actual = plan
        .records()
        .iter()
        .filter(|r| r.kind() == ControlRecordKind::Carrier)
        .map(|r| ControlCarrier::decode(&decode(r).payload).unwrap().payload)
        .collect::<Vec<_>>();
    assert_eq!(actual, original);
    assert!(
        matches!(&actual[1], ControlPayload::Table { roots, version: 8, .. } if roots.is_empty())
    );
}
