use super::*;

fn cut() -> RetainedObjectCut {
    let scope = |region| ControlScope {
        incarnation_high: 1,
        incarnation_low: u64::from(region) + 1,
        region,
    };
    RetainedObjectCut {
        regions: vec![scope(0), scope(1)],
        baseline: Some(Baseline {
            id: ControlBatchId {
                scope: scope(0),
                serial: 3,
                nonce: 5,
            },
            digest: [7; 32],
        }),
        streams: BTreeMap::from([
            (
                (0, 7),
                Some(ClosedLogPosition {
                    incarnation_high: 1,
                    incarnation_low: 1,
                    region: 0,
                    stream: 7,
                    log_block: 3,
                    log_generation: 1,
                    block_sequence: 4,
                    next_entry: 9,
                    final_txid: 2,
                }),
            ),
            ((1, 8), None),
        ]),
    }
}

#[test]
fn retained_cut_range_encoding_is_exact_across_tiny_and_unbounded_budgets() {
    let expected = cut().encode().unwrap();
    for budget in [
        ReadBudget { bytes: 1, work: 1 },
        ReadBudget { bytes: 56, work: 3 },
        ReadBudget {
            bytes: u64::MAX,
            work: u64::MAX,
        },
    ] {
        let mut cursor = RetainedCutEncodingCursor::new(cut());
        loop {
            let progress = cursor.step(budget).unwrap();
            assert!(progress.work <= budget.work && progress.bytes <= budget.bytes);
            assert!(progress.work > 0 || progress.done);
            if progress.done {
                break;
            }
        }
        let (actual, bytes) = cursor.finish().unwrap();
        assert_eq!(actual, cut());
        assert_eq!(bytes, expected);
        assert_eq!(RetainedObjectCut::decode(&bytes).unwrap(), actual);
    }
}

#[test]
fn retained_cut_encoder_checks_each_scope_and_boundary_before_exposing_bytes() {
    for bad in 0..4 {
        let mut cut = cut();
        match bad {
            0 => cut.regions[1] = cut.regions[0],
            1 => cut.baseline.as_mut().unwrap().id.serial = 0,
            2 => {
                cut.streams
                    .get_mut(&(0, 7))
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .next_entry = 0
            }
            3 => {
                cut.streams.insert((2, 9), None);
            }
            _ => unreachable!(),
        }
        assert!(cut.encode().is_err());
        let mut cursor = RetainedCutEncodingCursor::new(cut);
        let budget = ReadBudget { bytes: 1, work: 1 };
        loop {
            match cursor.step(budget) {
                Err(_) => break,
                Ok(progress) => assert!(!progress.done),
            }
        }
        assert!(cursor.step(budget).is_err());
        assert!(cursor.finish().is_err());
    }
}
