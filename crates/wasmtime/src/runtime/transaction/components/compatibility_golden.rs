//! Differential record of the component-compatibility rules (audit A5).
//!
//! `compatibility_golden.txt` records, as data, what the validation functions
//! answered before the rules were moved into one matrix: the accept/reject
//! result and the exact error text. It was generated at `0b7bd3d905` through
//! `TransactionLoggingScheme::validate_components` and
//! `logging::validate_interleaving`; since the matrix commit the same tuples
//! run through `compatibility::validate` and
//! `compatibility::validate_interleaving`, which reproduce it unchanged.
//!
//! Two kinds of lines:
//!
//! * `logging|...` lines are enumerated at run time in every build. They cover
//!   7 concurrency-control policies x 2 visibilities x 2 addressings x 3
//!   logging schemes x 2 interleave settings = 168 tuples through
//!   `compatibility::validate` and `compatibility::validate_interleaving`.
//!   These functions take the components as values, so no feature selection
//!   is involved. Until `compatibility::validate` dropped its unused collector
//!   parameter (2026-11-24), each tuple was also crossed with no collector and
//!   the 3 collectors (672 lines); the four lines of a tuple always agreed, and
//!   each of the 168 lines is their common answer with the collector field
//!   removed.
//! * `[build ...]` sections are per build. `TransactionBuildComponents::validate`,
//!   `compatibility::validate_gc` (through the automatic-GC schedule),
//!   `TransactionPersistentCollector::validate` and the cross-checks of
//!   `TransactionComponentConfig::validate` compare against, or depend on, the
//!   Cargo features this library was compiled with. A build asserts only its
//!   own section, keyed by the compiled components and collector features. The
//!   request side of each of those is still fully enumerated at run time
//!   (all 84 requested builds, all collectors, interleave and `max_slices`
//!   settings). The `gc|` and `config|…|auto=reclamation=` lines at the end of
//!   a section (added with rule 5) answer, per collector, both reclamation
//!   modes through `compatibility::validate_gc` and through the schedule.
//!
//! The offset-moving sections (`gc-offset-moving=true`) and the offsets with
//! `transaction-gc-parallel` sections were added with item E (ParallelSnapshot
//! under offset-moving, 2026-11-20); before it offset-moving builds were
//! exempt from this check.
//!
//! The five sections of persistent offsets with Undo or Redo (with and
//! without MVCC, and Undo with `transaction-gc-parallel`) were added with
//! phase 1 of in-place homes on offsets (2026-11-20): Undo, single-version,
//! is admitted there; the others record the phase gates of rule 7. Phase 2
//! admits Redo, single-version, and added its `transaction-gc-parallel`
//! section. Phase 3 retired rule 7: the 144 (of 672) `logging|` lines of offsets with
//! Undo or Redo under MVCC, optimistic validation or timestamp ordering, and
//! the 28 rule-7 answers of the two offset MVCC sections, now record what the
//! other rules answer. Phase 4 retired rule 6 (the moving epoch over in-place
//! homes) and added the eight sections of offsets with Undo or Redo under
//! `transaction-gc-offset-moving` (with and without MVCC and
//! `transaction-gc-parallel`); the 26 earlier sections are unchanged.
//!
//! Regenerate a section with
//! `cargo test -p wasmtime --lib --features <row> -- --ignored --nocapture print_compatibility_golden`.

use super::*;
use crate::runtime::transaction::{TransactionAddressingMode, TransactionVisibilityMode};
use crate::{
    TransactionGcReclamation, TransactionPersistentGcConfig, TransactionPersistentGcSchedule,
};

const GOLDEN: &str = include_str!("compatibility_golden.txt");

const POLICIES: [TransactionConcurrencyPolicy; 7] = [
    TransactionConcurrencyPolicy::LockBased,
    TransactionConcurrencyPolicy::NoWaitAbort,
    TransactionConcurrencyPolicy::StrictTwoPhaseLocking,
    TransactionConcurrencyPolicy::WoundWait,
    TransactionConcurrencyPolicy::WaitDie,
    TransactionConcurrencyPolicy::OptimisticValidation,
    TransactionConcurrencyPolicy::TimestampOrdering,
];
const VISIBILITIES: [TransactionVisibilityMode; 2] = [
    TransactionVisibilityMode::SingleVersion,
    TransactionVisibilityMode::Mvcc,
];
const ADDRESSINGS: [TransactionAddressingMode; 2] = [
    TransactionAddressingMode::ObjectTable,
    TransactionAddressingMode::PersistentOffset,
];
const SCHEMES: [TransactionLoggingScheme; 3] = [
    TransactionLoggingScheme::Zero,
    TransactionLoggingScheme::Undo,
    TransactionLoggingScheme::Redo,
];
const COLLECTORS: [TransactionPersistentCollector; 3] = [
    TransactionPersistentCollector::Reference,
    TransactionPersistentCollector::RetainedGraph,
    TransactionPersistentCollector::ParallelSnapshot,
];

fn outcome(result: Result<()>) -> String {
    match result {
        Ok(()) => "ok".to_string(),
        Err(error) => format!("err: {error}"),
    }
}

/// The 168 run-time enumerated tuples.
fn logging_lines() -> Vec<String> {
    let mut lines = Vec::new();
    for cc in POLICIES {
        for visibility in VISIBILITIES {
            for addressing in ADDRESSINGS {
                for scheme in SCHEMES {
                    let build = TransactionBuildComponents {
                        concurrency_control: cc,
                        visibility,
                        addressing,
                        logging: scheme,
                    };
                    for interleave in [false, true] {
                        let result = compatibility::validate(build).and_then(|()| {
                            compatibility::validate_interleaving(scheme, interleave)
                        });
                        lines.push(format!(
                            "logging|{cc:?}|{visibility:?}|{addressing:?}|{scheme:?}|interleave={interleave} => {}",
                            outcome(result)
                        ));
                    }
                }
            }
        }
    }
    lines
}

/// Section header: the compiled components and collector features.
fn build_header() -> String {
    let compiled = TransactionBuildComponents::compiled();
    format!(
        "[build {:?}|{:?}|{:?}|{:?}|gc-reference={} gc-retained={} gc-parallel={} gc-offset-moving={}]",
        compiled.concurrency_control,
        compiled.visibility,
        compiled.addressing,
        compiled.logging,
        cfg!(feature = "transaction-gc-reference"),
        cfg!(feature = "transaction-gc-retained"),
        cfg!(feature = "transaction-gc-parallel"),
        cfg!(feature = "transaction-gc-offset-moving"),
    )
}

/// This build's section body: the requests are enumerated, the answers depend
/// on the compiled components.
fn build_lines() -> Vec<String> {
    let mut lines = Vec::new();
    for cc in POLICIES {
        for visibility in VISIBILITIES {
            for addressing in ADDRESSINGS {
                for scheme in SCHEMES {
                    let requested = TransactionBuildComponents {
                        concurrency_control: cc,
                        visibility,
                        addressing,
                        logging: scheme,
                    };
                    lines.push(format!(
                        "validate|{cc:?}|{visibility:?}|{addressing:?}|{scheme:?} => {}",
                        outcome(requested.validate())
                    ));
                }
            }
        }
    }
    for collector in COLLECTORS {
        lines.push(format!(
            "collector|{collector:?} => {}",
            outcome(collector.validate())
        ));
        let storage = || TransactionStorageConfig::FileBacked {
            memory_path: "memory".into(),
            log_path: "log".into(),
            mode: TransactionStorageMode::Create { log_blocks: 1 },
        };
        let mut config = TransactionComponentConfig::new(storage());
        config.persistent_collector = collector;
        lines.push(format!(
            "config|{collector:?}|auto=none => {}",
            outcome(config.validate())
        ));
        for interleave in [false, true] {
            for max_slices in [None, Some(8)] {
                let mut config = TransactionComponentConfig::new(storage());
                config.persistent_collector = collector;
                config.automatic_gc = Some(TransactionPersistentGcSchedule {
                    gc: TransactionPersistentGcConfig {
                        interleave_transactions: interleave,
                        max_slices,
                        ..Default::default()
                    },
                    ..Default::default()
                });
                lines.push(format!(
                    "config|{collector:?}|auto=interleave={interleave} max_slices={max_slices:?} => {}",
                    outcome(config.validate())
                ));
            }
        }
    }
    let mut volatile = TransactionComponentConfig::new(TransactionStorageConfig::Volatile);
    volatile.automatic_gc = Some(TransactionPersistentGcSchedule::default());
    lines.push(format!("config|volatile|auto=default => {}", outcome(volatile.validate())));
    for collector in COLLECTORS {
        for reclamation in [
            TransactionGcReclamation::Compacting,
            TransactionGcReclamation::NonMoving,
        ] {
            let gc = TransactionPersistentGcConfig {
                reclamation,
                ..Default::default()
            };
            lines.push(format!(
                "gc|{collector:?}|reclamation={reclamation:?} => {}",
                outcome(compatibility::validate_gc(collector, gc))
            ));
            let mut config = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
                memory_path: "memory".into(),
                log_path: "log".into(),
                mode: TransactionStorageMode::Create { log_blocks: 1 },
            });
            config.persistent_collector = collector;
            config.automatic_gc = Some(TransactionPersistentGcSchedule {
                gc: TransactionPersistentGcConfig {
                    max_slices: Some(8),
                    ..gc
                },
                ..Default::default()
            });
            lines.push(format!(
                "config|{collector:?}|auto=reclamation={reclamation:?} max_slices=Some(8) => {}",
                outcome(config.validate())
            ));
        }
    }
    lines
}

#[test]
#[ignore = "prints the golden section of this build"]
fn print_compatibility_golden() {
    for line in logging_lines() {
        println!("{line}");
    }
    println!("{}", build_header());
    for line in build_lines() {
        println!("{line}");
    }
}

fn golden_section(header: &str) -> Option<Vec<&'static str>> {
    let mut lines = GOLDEN.lines().skip_while(|line| *line != header);
    lines.next()?;
    Some(
        lines
            .take_while(|line| !line.starts_with('['))
            .filter(|line| !line.is_empty())
            .collect(),
    )
}

#[test]
fn logging_rules_match_the_recorded_table() {
    let recorded: Vec<&str> = GOLDEN
        .lines()
        .filter(|line| line.starts_with("logging|"))
        .collect();
    let current = logging_lines();
    assert_eq!(recorded.len(), 168);
    assert_eq!(current.len(), recorded.len());
    for (current, recorded) in current.iter().zip(&recorded) {
        assert_eq!(current, recorded);
    }
}

#[test]
fn this_builds_validation_matches_its_recorded_section() {
    let header = build_header();
    let Some(recorded) = golden_section(&header) else {
        // Recorded: the feature sets of the eight check builds (and their gc
        // defaults), the `transaction-gc-parallel` suite builds (Zero, Undo,
        // Redo, each with and without MVCC), offsets with
        // `transaction-gc-parallel`, and the offset-moving builds (with and
        // without `transaction-gc-parallel`), each with and without MVCC.
        // Other compositions (another concurrency-control policy, or no
        // collector feature) assert nothing here.
        assert!(
            !(TransactionBuildComponents::compiled().concurrency_control
                == TransactionConcurrencyPolicy::LockBased
                && (cfg!(feature = "transaction-gc-retained")
                    || cfg!(feature = "transaction-gc-reference"))),
            "no recorded section for {header}"
        );
        return;
    };
    let current = build_lines();
    assert_eq!(current.len(), recorded.len(), "{header}");
    for (current, recorded) in current.iter().zip(&recorded) {
        assert_eq!(current, recorded, "{header}");
    }
}
