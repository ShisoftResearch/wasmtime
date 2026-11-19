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
//! | 2 | in-place homes need an addressing whose records may be overwritten in place | logging `IN_PLACE_OBJECTS`; addressing `MUTABLE_HOMES` | "… requires object-table addressing" |
//! | 3 | in-place homes need a policy that orders a home's readers and writers: single-version reads must exclude a committer; MVCC commits must hold write ownership through publish (R10) | logging `IN_PLACE_OBJECTS`; visibility `MULTIVERSION`; CC `READS_EXCLUDE_COMMITTER`, `HOLDS_WRITES_THROUGH_PUBLISH` | "… requires a lock-based concurrency control policy …" |
//! | 4 | interleaved marking over in-place homes needs a version store that reproduces E for the marker | logging `IN_PLACE_OBJECTS`; version store `SERVES_GC_E_VIEW` | "… has no home version store that reproduces E …" |
//! | – | collector × logging: every collector is admitted with every scheme | (rule 4 covers the concurrent markers) | – |
//! | – | the default collector of in-place homes is the reference collector | logging `IN_PLACE_OBJECTS` | – |
//!
//! Rules 1–3 run when checked persistent storage is configured or opened
//! ([`validate`]); rule 4 runs for each persistent GC call ([`validate_gc`]),
//! since interleaving is a per-call setting. Volatile storage skips the matrix:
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
use crate::runtime::transaction::{TransactionLoggingScheme, TransactionPersistentCollector};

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
    // Rule 2. Offset records are immutable: direct offsets keep version chains.
    ensure!(
        build.addressing.mutable_homes(),
        "{scheme:?} logging requires object-table addressing"
    );
    // Rule 3. Single-version reads of a home must not observe it mid-commit.
    // Under MVCC persistent object reads do not enter the policy (they read
    // their snapshot through the version store), but the per-object commit
    // order must still equal the MVCC stamp order (R10).
    let policy = build.concurrency_control;
    let orders_homes = if multiversion {
        policy.holds_writes_through_publish()
    } else {
        policy.reads_exclude_committer()
    };
    ensure!(
        orders_homes,
        "{scheme:?} logging requires a lock-based concurrency control policy, not {policy:?}"
    );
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

/// One persistent GC call: the collector's own contract
/// (`PersistentCollector::validate_gc`), then rule 4 for this build's scheme.
pub(crate) fn validate_gc(
    collector: TransactionPersistentCollector,
    config: TransactionPersistentGcConfig,
) -> Result<()> {
    collector.validate_gc(config)?;
    validate_interleaving(
        TransactionLoggingScheme::compiled(),
        config.interleave_transactions,
    )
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
