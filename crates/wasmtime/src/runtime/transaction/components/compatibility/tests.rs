use super::*;
use crate::runtime::transaction::{
    ConcurrencyControl, TransactionAddressingMode, TransactionVisibilityMode,
};

#[test]
fn zero_accepts_every_component_combination() {
    let build = TransactionBuildComponents {
        logging: TransactionLoggingScheme::Zero,
        ..TransactionBuildComponents::compiled()
    };
    for collector in [
        None,
        Some(TransactionPersistentCollector::Reference),
        Some(TransactionPersistentCollector::RetainedGraph),
        Some(TransactionPersistentCollector::ParallelSnapshot),
    ] {
        validate(build, collector).unwrap();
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
        let supported = TransactionBuildComponents {
            logging: scheme,
            ..supported
        };
        let reference = Some(TransactionPersistentCollector::Reference);
        validate(supported, reference).unwrap();
        validate(supported, None).unwrap();

        // MVCC needs a pre-image store (Undo, step 6a); Redo's delayed
        // install is not gated by the snapshot horizon yet (step 6b).
        let mvcc = TransactionBuildComponents {
            visibility: TransactionVisibilityMode::Mvcc,
            ..supported
        };
        match scheme {
            TransactionLoggingScheme::Undo => {
                validate(mvcc, reference).unwrap();
                for collector in [
                    TransactionPersistentCollector::RetainedGraph,
                    TransactionPersistentCollector::ParallelSnapshot,
                ] {
                    validate(mvcc, Some(collector)).unwrap();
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
                    assert!(validate(build, reference).is_err());
                }
                let offsets = TransactionBuildComponents {
                    addressing: TransactionAddressingMode::PersistentOffset,
                    ..mvcc
                };
                assert!(validate(offsets, reference).is_err());
            }
            _ => {
                let error = validate(mvcc, reference).unwrap_err();
                assert!(format!("{error}").contains("pre-image version store"), "{error}");
            }
        }

        let offsets = TransactionBuildComponents {
            addressing: TransactionAddressingMode::PersistentOffset,
            ..supported
        };
        assert!(validate(offsets, reference).is_err());

        for policy in [
            ConcurrencyControl::OptimisticValidation,
            ConcurrencyControl::TimestampOrdering,
        ] {
            let build = TransactionBuildComponents {
                concurrency_control: policy,
                ..supported
            };
            assert!(validate(build, reference).is_err());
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
            validate(build, reference).unwrap();
        }

        // Undo and Redo admit the concurrent collectors: their markers read E
        // through the home version store.
        for collector in [
            TransactionPersistentCollector::RetainedGraph,
            TransactionPersistentCollector::ParallelSnapshot,
        ] {
            validate(supported, Some(collector))
                .unwrap_or_else(|error| panic!("{scheme:?} {collector:?}: {error}"));
        }
    }
}

#[test]
fn interleaving_over_in_place_homes_needs_a_store_that_reproduces_e() {
    assert!(validate_interleaving(TransactionLoggingScheme::Undo, true).is_ok());
    assert!(validate_interleaving(TransactionLoggingScheme::Undo, false).is_ok());
    assert!(validate_interleaving(TransactionLoggingScheme::Redo, true).is_ok());
    assert!(validate_interleaving(TransactionLoggingScheme::Redo, false).is_ok());
    // Zero keeps no in-place homes: its collectors interleave as before.
    assert!(validate_interleaving(TransactionLoggingScheme::Zero, true).is_ok());
}

#[test]
fn collector_defaults_are_unchanged_and_defaults_only() {
    let with = |logging| TransactionBuildComponents {
        logging,
        ..TransactionBuildComponents::compiled()
    };
    assert_eq!(
        default_collector(with(TransactionLoggingScheme::Undo)),
        Some(TransactionPersistentCollector::Reference)
    );
    assert_eq!(
        default_collector(with(TransactionLoggingScheme::Redo)),
        Some(TransactionPersistentCollector::Reference)
    );
    assert_eq!(default_collector(with(TransactionLoggingScheme::Zero)), None);
    // Only a default: every collector is admitted.
    let supported = TransactionBuildComponents {
        concurrency_control: ConcurrencyControl::LockBased,
        visibility: TransactionVisibilityMode::SingleVersion,
        addressing: TransactionAddressingMode::ObjectTable,
        logging: TransactionLoggingScheme::Undo,
    };
    for logging in [TransactionLoggingScheme::Undo, TransactionLoggingScheme::Redo] {
        for collector in TransactionPersistentCollector::ALL {
            validate(TransactionBuildComponents { logging, ..supported }, Some(collector))
                .unwrap();
        }
    }
}
