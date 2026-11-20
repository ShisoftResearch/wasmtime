use super::*;
use crate::runtime::transaction::{
    TransactionConcurrencyPolicy, TransactionAddressingMode, TransactionVisibilityMode,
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
        concurrency_control: TransactionConcurrencyPolicy::LockBased,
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

        // MVCC needs a version store that serves snapshots: Undo's
        // pre-images (step 6a) and Redo's delayed installs gated by the
        // snapshot horizon (step 6b) both do.
        let mvcc = TransactionBuildComponents {
            visibility: TransactionVisibilityMode::Mvcc,
            ..supported
        };
        assert!(scheme.version_store().serves_snapshots());
        validate(mvcc, reference).unwrap();
        for collector in [
            TransactionPersistentCollector::RetainedGraph,
            TransactionPersistentCollector::ParallelSnapshot,
        ] {
            validate(mvcc, Some(collector)).unwrap();
        }
        // Rule 3 under MVCC: every policy holds its write set through
        // publish (write locks or the certification permit), so R10 holds
        // for the optimistic and timestamp policies too (item C).
        for policy in [
            TransactionConcurrencyPolicy::OptimisticValidation,
            TransactionConcurrencyPolicy::TimestampOrdering,
        ] {
            assert!(policy.holds_writes_through_publish());
            let build = TransactionBuildComponents {
                concurrency_control: policy,
                ..mvcc
            };
            validate(build, reference)
                .unwrap_or_else(|error| panic!("{scheme:?} {policy:?} MVCC: {error}"));
        }
        // The remaining rules still apply under MVCC.
        let offsets = TransactionBuildComponents {
            addressing: TransactionAddressingMode::PersistentOffset,
            ..mvcc
        };
        assert!(validate(offsets, reference).is_err());

        // Rule 2 admits offsets (singleton-chain homes, design D1); rule 7
        // stages them: Undo, single-version, reads that exclude a committer
        // (Redo is phase 2, MVCC above phase 3). Rule 6 (per GC call) refuses
        // the moving epoch until phase 4.
        let offsets = TransactionBuildComponents {
            addressing: TransactionAddressingMode::PersistentOffset,
            ..supported
        };
        let staged = scheme == TransactionLoggingScheme::Undo;
        assert_eq!(
            validate(offsets, reference).is_ok(),
            staged,
            "{scheme:?} on offsets: {:?}",
            validate(offsets, reference)
        );
        for policy in [
            TransactionConcurrencyPolicy::OptimisticValidation,
            TransactionConcurrencyPolicy::TimestampOrdering,
        ] {
            let build = TransactionBuildComponents {
                concurrency_control: policy,
                ..offsets
            };
            assert!(validate(build, reference).is_err(), "{scheme:?} {policy:?} on offsets");
        }

        // Rule 3, single-version: these policies' reads do not exclude a
        // committer, and the scheme's store validates current reads instead.
        assert!(scheme.version_store().validates_current_reads());
        for policy in [
            TransactionConcurrencyPolicy::OptimisticValidation,
            TransactionConcurrencyPolicy::TimestampOrdering,
        ] {
            assert!(!policy.reads_exclude_committer());
            let build = TransactionBuildComponents {
                concurrency_control: policy,
                ..supported
            };
            validate(build, reference)
                .unwrap_or_else(|error| panic!("{scheme:?} {policy:?}: {error}"));
        }
        for policy in [
            TransactionConcurrencyPolicy::NoWaitAbort,
            TransactionConcurrencyPolicy::StrictTwoPhaseLocking,
            TransactionConcurrencyPolicy::WoundWait,
            TransactionConcurrencyPolicy::WaitDie,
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
        concurrency_control: TransactionConcurrencyPolicy::LockBased,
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

/// Rule 5 over component values: NonMoving is admitted where no survivor-
/// moving step of a cycle is mandatory; Compacting everywhere.
#[test]
fn non_moving_reclamation_needs_every_moving_step_to_be_skippable() {
    let build = |addressing, logging| TransactionBuildComponents {
        concurrency_control: TransactionConcurrencyPolicy::LockBased,
        visibility: TransactionVisibilityMode::SingleVersion,
        addressing,
        logging,
    };
    let table = TransactionAddressingMode::ObjectTable;
    let offsets = TransactionAddressingMode::PersistentOffset;
    for collector in TransactionPersistentCollector::ALL {
        for addressing in [table, offsets] {
            for logging in [
                TransactionLoggingScheme::Zero,
                TransactionLoggingScheme::Undo,
                TransactionLoggingScheme::Redo,
            ] {
                validate_reclamation(
                    build(addressing, logging),
                    collector,
                    TransactionGcReclamation::Compacting,
                )
                .unwrap();
            }
        }
        // In-place homes: compaction is a separate, skippable step.
        for logging in [TransactionLoggingScheme::Undo, TransactionLoggingScheme::Redo] {
            validate_reclamation(
                build(table, logging),
                collector,
                TransactionGcReclamation::NonMoving,
            )
            .unwrap_or_else(|error| panic!("{logging:?} {collector:?}: {error}"));
        }
        // Zero over the object table: its control capture, which no cycle
        // skips, witnesses survivors where they lie in a NonMoving cycle.
        validate_reclamation(
            build(table, TransactionLoggingScheme::Zero),
            collector,
            TransactionGcReclamation::NonMoving,
        )
        .unwrap_or_else(|error| panic!("Zero object table {collector:?}: {error}"));
        // Zero over offsets certifies survivors in place: non-moving already,
        // unless the moving epoch of offset relocation follows the cycle.
        let zero_offsets = validate_reclamation(
            build(offsets, TransactionLoggingScheme::Zero),
            collector,
            TransactionGcReclamation::NonMoving,
        );
        if cfg!(feature = "transaction-gc-offset-moving") && collector.supports_offset_relocation()
        {
            assert_eq!(
                format!("{}", zero_offsets.unwrap_err()),
                format!(
                    "{collector:?} collection relocates the live PersistentOffset graph when a cycle completes: NonMoving reclamation is unsupported"
                )
            );
        } else {
            zero_offsets.unwrap_or_else(|error| panic!("{collector:?}: {error}"));
        }
    }
    // Both addressing modes witness; only the object table also copies.
    assert!(table.gc_witnesses_survivors() && offsets.gc_witnesses_survivors());
    // Both concurrent collectors relocate offsets; Reference never does.
    assert!(TransactionPersistentCollector::RetainedGraph.supports_offset_relocation());
    assert!(TransactionPersistentCollector::ParallelSnapshot.supports_offset_relocation());
    assert!(!TransactionPersistentCollector::Reference.supports_offset_relocation());
}

/// The proof a control capture gives a survivor at its ordinary publication:
/// the object table copies in a compacting cycle and witnesses in a
/// NonMoving one; offsets always witness.
#[test]
fn survivor_proof_follows_the_addressing_facts_and_the_cycle() {
    use crate::runtime::transaction::addressing::{
        ObjectTableAddressing, SurvivorProof, survivor_proof,
    };
    assert_eq!(
        survivor_proof::<ObjectTableAddressing>(TransactionGcReclamation::Compacting),
        SurvivorProof::Copy
    );
    assert_eq!(
        survivor_proof::<ObjectTableAddressing>(TransactionGcReclamation::NonMoving),
        SurvivorProof::Witness
    );
    #[cfg(feature = "transaction-address-offset")]
    for reclamation in [
        TransactionGcReclamation::Compacting,
        TransactionGcReclamation::NonMoving,
    ] {
        assert_eq!(
            survivor_proof::<crate::runtime::transaction::addressing::PersistentOffset>(
                reclamation
            ),
            SurvivorProof::Witness
        );
    }
}

/// `validate_gc` applies rule 5 for this build, after the collector's own
/// contract.
#[test]
fn validate_gc_applies_the_reclamation_rule_of_this_build() {
    let build = TransactionBuildComponents::compiled();
    for collector in TransactionPersistentCollector::ALL {
        let config = TransactionPersistentGcConfig {
            reclamation: TransactionGcReclamation::NonMoving,
            ..Default::default()
        };
        let expected = collector
            .validate_gc(config)
            .and_then(|()| validate_reclamation(build, collector, config.reclamation));
        assert_eq!(
            validate_gc(collector, config).map_err(|e| format!("{e}")),
            expected.map_err(|e| format!("{e}")),
            "{collector:?}"
        );
    }
}

/// Rule 6: over in-place homes a GC call whose collector would end with the
/// offset moving epoch is refused until phase 4; Zero and collectors without
/// offset relocation are unaffected.
#[test]
fn in_place_homes_refuse_the_offset_moving_epoch() {
    let moving = TransactionAddressingMode::PersistentOffset.gc_moving_epoch();
    for scheme in [
        TransactionLoggingScheme::Zero,
        TransactionLoggingScheme::Undo,
        TransactionLoggingScheme::Redo,
    ] {
        let build = TransactionBuildComponents {
            concurrency_control: TransactionConcurrencyPolicy::LockBased,
            visibility: TransactionVisibilityMode::SingleVersion,
            addressing: TransactionAddressingMode::PersistentOffset,
            logging: scheme,
        };
        for collector in TransactionPersistentCollector::ALL {
            let refused = scheme.in_place_objects()
                && collector.supports_offset_relocation()
                && moving;
            assert_eq!(
                validate_moving_epoch(build, collector).is_err(),
                refused,
                "{scheme:?} {collector:?}"
            );
        }
    }
}
