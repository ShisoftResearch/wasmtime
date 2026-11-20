//! The component compatibility matrix: every rule that involves two
//! components, in one place.
//!
//! Each component states only facts about itself (a trait constant, mirrored
//! by a `const fn` on its public enum so that combinations not compiled into
//! this library can be validated too). The rules below combine those facts.
//! No component trait names another component's variants.
//!
//! | # | Rule | Facts combined | Error |
//! |---|---|---|---|
//! | 1 | in-place homes under MVCC need a version store that serves snapshots | logging `IN_PLACE_OBJECTS`; version store `SERVES_SNAPSHOTS`; visibility `MULTIVERSION` | "… requires single-version visibility …" |
//! | 2 | in-place homes need an addressing whose records may be overwritten in place | logging `IN_PLACE_OBJECTS`; addressing `MUTABLE_HOMES` | "… requires an addressing whose homes may be overwritten in place" |
//! | 3 | in-place homes need a home's readers and writers ordered: a single-version read must exclude a committer or be validated by the version store; MVCC commits must hold their write set through publish (R10) | logging `IN_PLACE_OBJECTS`; visibility `MULTIVERSION`; CC `READS_EXCLUDE_COMMITTER`, `HOLDS_WRITES_THROUGH_PUBLISH`; version store `VALIDATES_CURRENT_READS` | "… requires reads that exclude a committer or a version store that validates them …", "… requires a commit that holds its writes through publish …" |
//! | 4 | interleaved marking over in-place homes needs a version store that reproduces E for the marker | logging `IN_PLACE_OBJECTS`; version store `SERVES_GC_E_VIEW` | "… has no home version store that reproduces E …" |
//! | 5 | a non-moving reclamation needs every survivor-moving step of a cycle to be skippable: a control capture that cannot be skipped must be able to witness survivors where they lie, and no offset moving epoch | logging `GC_CONTROL_CAPTURE`; addressing `GC_WITNESSES_SURVIVORS`, `GC_MOVING_EPOCH`; collector `OFFSET_RELOCATION`; GC config `reclamation` | "… cannot witness survivors in its control capture …", "… relocates the live … graph when a cycle completes …" |
//! | 6 | in-place homes are not supported with the offset moving epoch yet (design 2026-11-20, phase 4: drained store, image floor, frame carriers): a GC call whose collector would end the cycle with it is refused | logging `IN_PLACE_OBJECTS`; addressing `GC_MOVING_EPOCH`; collector `OFFSET_RELOCATION` | "… not supported with the offset moving epoch yet" |
//! | 7 | in-place homes on an addressing whose out-of-place versions are chain records (offsets) are staged by the design's phases: Undo with single-version reads that exclude a committer, until Redo (phase 2) and MVCC (phase 3) land | logging `IN_PLACE_OBJECTS`, `HOMES_AFTER_COMMIT`; addressing `OUT_OF_PLACE_HISTORY_IN_RECORDS`; visibility `MULTIVERSION`; CC `READS_EXCLUDE_COMMITTER` | "… on … addressing is not supported yet: …" |
//! | – | collector × logging: every collector is admitted with every scheme | (rule 4 covers the concurrent markers) | – |
//! | – | the default collector of in-place homes is the reference collector | logging `IN_PLACE_OBJECTS` | – |
//!
//! Rules 1–3 and 7 run when checked persistent storage is configured or
//! opened ([`validate`]); rules 4–6 run for each persistent GC call
//! ([`validate_gc`], also through an automatic GC schedule), since
//! interleaving and reclamation are per-call settings. Volatile storage skips the matrix:
//! volatile logs fall back to publications, so no home is overwritten in place.
//!
//! Rules that stay elsewhere, because they need more than the components:
//!
//! - storage × module: native PMEM backends reject transactional linear
//!   memory, and persistent-offset storage rejects `Config::guest_debug`
//!   (`reopen.rs`, at the setup boundary: they need the module and engine);
//! - automatic GC × storage: an automatic schedule needs checked persistent
//!   storage (`TransactionComponentConfig::validate`);
//! - collector × collector strategy: the parallel-snapshot collector is
//!   unavailable with `transaction-gc-offset-moving`
//!   (`ParallelSnapshot::AVAILABLE`);
//! - Cargo feature implications: `transaction-logging-undo`/`-redo` enable
//!   `transaction-gc-reference` (the default collector above), and
//!   `transaction-gc-offset-moving` enables `transaction-address-offset` and
//!   `transaction-gc-retained`;
//! - build exclusivity: at most one concurrency-control policy and one
//!   logging scheme (`compile_error!` in `config.rs` and `logging/mod.rs`).

use super::TransactionBuildComponents;
use crate::runtime::transaction::state::TransactionPersistentGcConfig;
use crate::prelude::*;
use crate::runtime::transaction::{
    TransactionGcReclamation, TransactionLoggingScheme, TransactionPersistentCollector,
};

/// Rules 1–3: the components a checked persistent store binds when it is
/// created or opened.
///
/// `collector` is the store's collector. No rule rejects a collector for a
/// build today (the concurrent markers read E through the version store, which
/// rule 4 requires), so it only completes the tuple the matrix is defined over.
pub(crate) fn validate(
    build: TransactionBuildComponents,
    collector: Option<TransactionPersistentCollector>,
) -> Result<()> {
    let _ = collector;
    let scheme = build.logging;
    // Out-of-place versions (Zero) support every combination they supported
    // before the logging schemes existed.
    if !scheme.in_place_objects() {
        return Ok(());
    }
    let multiversion = build.visibility.multiversion();
    // Rule 1. An MVCC snapshot reads the versions of an in-place object that
    // the home does not hold from the version store: older ones (Undo
    // pre-images) or committed images not installed yet (Redo).
    ensure!(
        !multiversion || scheme.version_store().serves_snapshots(),
        "{scheme:?} logging requires single-version visibility; MVCC with in-place object homes needs a version store that serves snapshots"
    );
    // Rule 2. The addressing must let a record be one object's home that
    // commits overwrite in place (offsets: a singleton chain whose frame and
    // metadata stay immutable, design D1).
    let addressing = build.addressing;
    ensure!(
        addressing.mutable_homes(),
        "{scheme:?} logging requires an addressing whose homes may be overwritten in place, not {addressing:?}"
    );

    // Rule 3. A single-version read of a home must not observe it
    // mid-commit: either the policy's reads exclude a committer (lock-based
    // policies), or the read is validated by the version store (newest
    // committed version; a home copy is kept only if no chain mutation
    // overlapped it), which `VALIDATED_HOME_READS` selects for the other
    // policies. Under MVCC persistent object reads do not enter the policy
    // (they read their snapshot through the version store), but the
    // per-object commit order must still equal the MVCC stamp order (R10),
    // so the commit must hold its write set through publish: by its write
    // locks or by the certification permit.
    let policy = build.concurrency_control;
    if multiversion {
        ensure!(
            policy.holds_writes_through_publish(),
            "{scheme:?} logging requires a commit that holds its writes through publish; {policy:?} does not"
        );
    } else {
        ensure!(
            policy.reads_exclude_committer() || scheme.version_store().validates_current_reads(),
            "{scheme:?} logging requires reads that exclude a committer or a version store that validates them, not {policy:?}"
        );
    }
    // Rule 7 (phased, design 2026-11-20). In-place homes on an addressing
    // whose out-of-place versions are chain records (offsets) are admitted
    // for the configuration phase 1 implements: Undo (homes written before
    // the commit point), single-version, reads that exclude a committer (the
    // offset read path does not use the store's validated read yet).
    if addressing.out_of_place_history_in_records() {
        ensure!(
            !scheme.homes_after_commit(),
            "{scheme:?} logging on {addressing:?} addressing is not supported yet: in-place homes written after the commit point (phase 2)"
        );
        ensure!(
            !multiversion,
            "{scheme:?} logging on {addressing:?} addressing is not supported yet: MVCC over in-place homes (phase 3)"
        );
        ensure!(
            policy.reads_exclude_committer(),
            "{scheme:?} logging on {addressing:?} addressing is not supported yet: reads that do not exclude a committer ({policy:?})"
        );
    }
    Ok(())
}

/// Rule 4: interleaved marking admits transactions between marking increments.
/// Over in-place homes, which a later commit overwrites, it is sound only when
/// the scheme's version store reproduces the E version for the marker.
pub(crate) fn validate_interleaving(
    scheme: TransactionLoggingScheme,
    interleave: bool,
) -> Result<()> {
    ensure!(
        !interleave || !scheme.in_place_objects() || scheme.version_store().serves_gc_e_view(),
        "{scheme:?} logging has no home version store that reproduces E: interleave_transactions is unsupported"
    );
    Ok(())
}

/// Rule 5: a [`TransactionGcReclamation::NonMoving`] cycle must not move an
/// object, so every step of the cycle that moves survivors must be one the
/// cycle can skip. The moving steps and the facts that own them:
///
/// - in-place compaction (in-place logging): a separate step after the
///   whole-dead pass; skipped, so in-place schemes admit both modes;
/// - the control capture (`LoggingScheme::GC_CONTROL_CAPTURE`, Zero): the
///   recovery baseline, never skipped. It is non-moving when the addressing
///   can certify a survivor with a witness where it lies
///   (`GC_WITNESSES_SURVIVORS`): offsets always witness, and the object table
///   witnesses in a NonMoving cycle instead of copying
///   (`addressing::survivor_proof`, with `GC_COPIES_SURVIVORS`). Zero's mixed
///   cleaner runs only beside a copying capture, so a NonMoving cycle skips
///   it. Every shipped addressing witnesses, so this clause admits every
///   build; it stays as the condition a new addressing must meet;
/// - the moving epoch of offset relocation (`Addressing::GC_MOVING_EPOCH`
///   with `PersistentCollector::OFFSET_RELOCATION`): its control authority is
///   bootstrapped before marking, never skipped.
pub(crate) fn validate_reclamation(
    build: TransactionBuildComponents,
    collector: TransactionPersistentCollector,
    reclamation: TransactionGcReclamation,
) -> Result<()> {
    if reclamation.moves_survivors() {
        return Ok(());
    }
    let scheme = build.logging;
    let addressing = build.addressing;
    ensure!(
        !scheme.gc_control_capture() || addressing.gc_witnesses_survivors(),
        "{scheme:?} logging with {addressing:?} addressing cannot witness survivors in its control capture, the recovery baseline, so it copies every survivor: NonMoving reclamation is unsupported"
    );
    ensure!(
        !collector.supports_offset_relocation() || !addressing.gc_moving_epoch(),
        "{collector:?} collection relocates the live {addressing:?} graph when a cycle completes: NonMoving reclamation is unsupported"
    );
    Ok(())
}

/// Rule 6 (until phase 4 of the in-place offset design): the offset moving
/// epoch rewrites references, which over in-place homes needs the home store
/// drained, earlier images made dead and frame-only carriers. A GC call whose
/// collector would end its cycle with the epoch is refused.
pub(crate) fn validate_moving_epoch(
    build: TransactionBuildComponents,
    collector: TransactionPersistentCollector,
) -> Result<()> {
    let (scheme, addressing) = (build.logging, build.addressing);
    ensure!(
        !scheme.in_place_objects()
            || !collector.supports_offset_relocation()
            || !addressing.gc_moving_epoch(),
        "{scheme:?} logging with in-place object homes is not supported with the offset moving epoch yet ({collector:?} collection)"
    );
    Ok(())
}

/// One persistent GC call: the collector's own contract
/// (`PersistentCollector::validate_gc`), then rules 4 and 5 for this build.
pub(crate) fn validate_gc(
    collector: TransactionPersistentCollector,
    config: TransactionPersistentGcConfig,
) -> Result<()> {
    collector.validate_gc(config)?;
    let build = TransactionBuildComponents::compiled();
    validate_interleaving(build.logging, config.interleave_transactions)?;
    validate_moving_epoch(build, collector)?;
    validate_reclamation(build, collector, config.reclamation)
}

/// The collector a build selects when none is configured, if the matrix names
/// one; `None` leaves it to the build's collector features
/// (`TransactionPersistentCollector::default`).
///
/// In-place homes default to the reference collector, so existing
/// configurations keep it; the concurrent collectors are selected explicitly.
/// Only a default: rule 4 and the collector row admit every collector.
pub(crate) const fn default_collector(
    build: TransactionBuildComponents,
) -> Option<TransactionPersistentCollector> {
    if build.logging.in_place_objects() {
        Some(TransactionPersistentCollector::Reference)
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
