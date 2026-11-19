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

        // MVCC needs a pre-image store (Undo, step 6a); Redo's delayed
        // install is not gated by the snapshot horizon yet (step 6b).
        let mvcc = TransactionBuildComponents {
            visibility: TransactionVisibilityMode::Mvcc,
            ..supported
        };
        match scheme {
            TransactionLoggingScheme::Undo => {
                scheme.validate_components(mvcc, reference).unwrap();
                for collector in [
                    TransactionPersistentCollector::RetainedGraph,
                    TransactionPersistentCollector::ParallelSnapshot,
                ] {
                    scheme.validate_components(mvcc, Some(collector)).unwrap();
                }
                // The remaining rules still apply under MVCC.
                for policy in [
                    ConcurrencyControl::OptimisticValidation,
                    ConcurrencyControl::TimestampOrdering,
                ] {
                    let build = TransactionBuildComponents {
                        concurrency_control: policy,
                        ..mvcc
                    };
                    assert!(scheme.validate_components(build, reference).is_err());
                }
                let offsets = TransactionBuildComponents {
                    addressing: TransactionAddressingMode::PersistentOffset,
                    ..mvcc
                };
                assert!(scheme.validate_components(offsets, reference).is_err());
            }
            _ => {
                let error = scheme.validate_components(mvcc, reference).unwrap_err();
                assert!(format!("{error}").contains("pre-image version store"), "{error}");
            }
        }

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

        // Undo and Redo admit the concurrent collectors: their markers read E
        // through the home version store.
        for collector in [
            TransactionPersistentCollector::RetainedGraph,
            TransactionPersistentCollector::ParallelSnapshot,
        ] {
            scheme
                .validate_components(supported, Some(collector))
                .unwrap_or_else(|error| panic!("{scheme:?} {collector:?}: {error}"));
        }
    }
}

#[test]
fn interleaving_over_in_place_homes_needs_a_store_that_reproduces_e() {
    assert!(validate_interleaving::<UndoLogging>(true).is_ok());
    assert!(validate_interleaving::<UndoLogging>(false).is_ok());
    assert!(validate_interleaving::<RedoLogging>(true).is_ok());
    assert!(validate_interleaving::<RedoLogging>(false).is_ok());
    // Zero keeps no in-place homes: its collectors interleave as before.
    assert!(validate_interleaving::<ZeroLogging>(true).is_ok());
}

#[test]
fn collector_defaults_are_unchanged_and_defaults_only() {
    assert_eq!(
        <UndoLogging as LoggingScheme>::DEFAULT_COLLECTOR,
        Some(TransactionPersistentCollector::Reference)
    );
    assert_eq!(
        <RedoLogging as LoggingScheme>::DEFAULT_COLLECTOR,
        Some(TransactionPersistentCollector::Reference)
    );
    assert_eq!(<ZeroLogging as LoggingScheme>::DEFAULT_COLLECTOR, None);
    for scheme in [UndoLogging::ALLOWED_COLLECTORS, RedoLogging::ALLOWED_COLLECTORS] {
        assert!(scheme.contains(&TransactionPersistentCollector::Reference));
    }
}
