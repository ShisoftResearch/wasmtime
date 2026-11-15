use super::*;

#[test]
fn manifest_codes_round_trip_and_zero_is_unchanged() {
    for scheme in [
        TransactionLoggingScheme::Zero,
        TransactionLoggingScheme::Undo,
        TransactionLoggingScheme::Redo,
    ] {
        let bits = scheme.manifest_bits();
        assert_eq!(bits & !TransactionLoggingScheme::MANIFEST_MASK, 0);
        // The collector's format lives in the low nibble; both must survive.
        for format in 1..=7u8 {
            assert_eq!(
                TransactionLoggingScheme::from_manifest_bits(format | bits).unwrap(),
                scheme
            );
        }
    }
    assert_eq!(TransactionLoggingScheme::Zero.manifest_bits(), 0);
    assert!(TransactionLoggingScheme::from_manifest_bits(0b0011_0001).is_err());
}

#[test]
fn zero_accepts_every_component_combination() {
    let build = TransactionBuildComponents::compiled();
    for collector in [
        None,
        Some(TransactionPersistentCollector::Reference),
        Some(TransactionPersistentCollector::RetainedGraph),
        Some(TransactionPersistentCollector::ParallelSnapshot),
    ] {
        TransactionLoggingScheme::Zero
            .validate_components(build, collector)
            .unwrap();
    }
}

#[test]
fn in_place_schemes_reject_unsupported_components() {
    let supported = TransactionBuildComponents {
        concurrency_control: ConcurrencyControl::LockBased,
        visibility: TransactionVisibilityMode::SingleVersion,
        addressing: TransactionAddressingMode::ObjectTable,
        logging: TransactionLoggingScheme::Undo,
    };
    for scheme in [TransactionLoggingScheme::Undo, TransactionLoggingScheme::Redo] {
        let reference = Some(TransactionPersistentCollector::Reference);
        scheme.validate_components(supported, reference).unwrap();
        scheme.validate_components(supported, None).unwrap();

        let mvcc = TransactionBuildComponents {
            visibility: TransactionVisibilityMode::Mvcc,
            ..supported
        };
        assert!(scheme.validate_components(mvcc, reference).is_err());

        let offsets = TransactionBuildComponents {
            addressing: TransactionAddressingMode::PersistentOffset,
            ..supported
        };
        assert!(scheme.validate_components(offsets, reference).is_err());

        for policy in [
            ConcurrencyControl::OptimisticValidation,
            ConcurrencyControl::TimestampOrdering,
        ] {
            let build = TransactionBuildComponents {
                concurrency_control: policy,
                ..supported
            };
            assert!(scheme.validate_components(build, reference).is_err());
        }
        for policy in [
            ConcurrencyControl::NoWaitAbort,
            ConcurrencyControl::StrictTwoPhaseLocking,
            ConcurrencyControl::WoundWait,
            ConcurrencyControl::WaitDie,
        ] {
            let build = TransactionBuildComponents {
                concurrency_control: policy,
                ..supported
            };
            scheme.validate_components(build, reference).unwrap();
        }

        for collector in [
            TransactionPersistentCollector::RetainedGraph,
            TransactionPersistentCollector::ParallelSnapshot,
        ] {
            assert!(
                scheme
                    .validate_components(supported, Some(collector))
                    .is_err()
            );
        }
    }
}
