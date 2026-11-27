use crate::prelude::*;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;

use super::{TransactionConcurrencyPolicy, GranuleId, TransactionId};

/// Fx-style mixing over the derived `Hash` of a granule.
struct ShardHasher(u64);

impl core::hash::Hasher for ShardHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }
    fn write_u8(&mut self, value: u8) {
        self.write_u64(value.into());
    }
    fn write_u32(&mut self, value: u32) {
        self.write_u64(value.into());
    }
    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x51_7cc1_b727_220a_95);
    }
    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }
    fn write_isize(&mut self, value: isize) {
        self.write_u64(value as u64);
    }
}

/// A well-mixed hash of a granule; shard by its top bits.
pub(crate) fn granule_hash(granule: &GranuleId) -> u64 {
    use core::hash::{Hash, Hasher};
    let mut hasher = ShardHasher(0);
    granule.hash(&mut hasher);
    hasher.finish()
}

#[cfg(any(feature = "transaction-cc-lockbased", not(feature = "transaction")))]
mod lock_based;
#[cfg(feature = "transaction-cc-nowait-abort")]
mod no_wait_abort;
// The certification authority is one shared component: every MVCC commit and
// every single-version commit of a certifying policy (`CERTIFIES_COMMITS`)
// takes a permit from it. It is compiled into every build; whether a commit
// takes a permit is decided by the constants below.
mod optimistic_certification;
#[cfg(feature = "transaction-cc-optimistic-validation")]
mod optimistic_validation;
#[cfg(feature = "transaction-cc-strict-2pl")]
mod strict_2pl;
#[cfg(feature = "transaction-cc-timestamp-ordering")]
mod timestamp_ordering;
#[cfg(any(
    feature = "transaction-cc-wait-die",
    feature = "transaction-cc-wound-wait"
))]
mod lock_table;
#[cfg(feature = "transaction-cc-wait-die")]
mod wait_die;
#[cfg(feature = "transaction-cc-wound-wait")]
mod wound_wait;

#[cfg(all(test, feature = "transaction-cc-lockbased"))]
pub(crate) use self::lock_based::LockBased;
#[cfg(all(test, feature = "transaction-cc-lockbased"))]
pub(crate) use self::lock_based::{LockBasedConflictKindForTest, LockBasedSnapshotForTest};
// Only the certification tests read it, and they need a certifying build.
#[cfg(all(
    test,
    any(
        not(feature = "transaction-cc-strict-2pl"),
        feature = "transaction-mvcc"
    )
))]
pub(crate) use self::optimistic_certification::CertificationMode;
pub(crate) use self::optimistic_certification::{
    OptimisticCertificationAuthority, OptimisticCertificationPermit,
};
#[cfg(feature = "transaction-mvcc")]
pub(crate) type MvccCertificationAuthority = OptimisticCertificationAuthority;
#[cfg(feature = "transaction-mvcc")]
pub(crate) type MvccCertificationPermit = OptimisticCertificationPermit;
#[cfg(feature = "transaction-cc-nowait-abort")]
pub(crate) use self::no_wait_abort::NoWaitAbort;
#[cfg(all(test, feature = "transaction-cc-nowait-abort"))]
pub(crate) use self::no_wait_abort::NoWaitAbortConflictKindForTest;
#[cfg(feature = "transaction-cc-optimistic-validation")]
pub(crate) use self::optimistic_validation::OptimisticValidation;
#[cfg(all(test, feature = "transaction-cc-optimistic-validation"))]
pub(crate) use self::optimistic_validation::OptimisticValidationConflictKindForTest;
#[cfg(feature = "transaction-cc-strict-2pl")]
pub(crate) use self::strict_2pl::StrictTwoPhaseLocking;
#[cfg(all(test, feature = "transaction-cc-strict-2pl"))]
pub(crate) use self::strict_2pl::StrictTwoPhaseLockingConflictKindForTest;
#[cfg(feature = "transaction-cc-timestamp-ordering")]
pub(crate) use self::timestamp_ordering::TimestampOrdering;
#[cfg(all(test, feature = "transaction-cc-timestamp-ordering"))]
pub(crate) use self::timestamp_ordering::TimestampOrderingConflictKindForTest;
#[cfg(feature = "transaction-cc-wait-die")]
pub(crate) use self::wait_die::WaitDie;
#[cfg(all(test, feature = "transaction-cc-wait-die"))]
pub(crate) use self::wait_die::WaitDieConflictKindForTest;
#[cfg(feature = "transaction-cc-wound-wait")]
pub(crate) use self::wound_wait::WoundWait;
#[cfg(all(test, feature = "transaction-cc-wound-wait"))]
pub(crate) use self::wound_wait::WoundWaitConflictKindForTest;

// The build's concurrency-control policy: one arm per `transaction-cc-*`
// feature, first match wins. Exactly one is required with `transaction`;
// `build.rs` (`check_transaction_component_selection`) rejects zero or two
// before compilation, and the last arm rejects zero here too. Without
// `transaction` the lock-based policy names the type.
cfg_select! {
    any(feature = "transaction-cc-lockbased", not(feature = "transaction")) => {
        /// The build's concurrency-control policy: `LockBased`, under
        /// `transaction-cc-lockbased` (wasmtime's default feature set) or when
        /// `transaction` is off. The other arms select `NoWaitAbort`,
        /// `OptimisticValidation`, `StrictTwoPhaseLocking`, `TimestampOrdering`,
        /// `WaitDie` or `WoundWait`, one per `transaction-cc-*` feature.
        pub(crate) type SelectedConcurrencyControl = lock_based::LockBased;
    }
    feature = "transaction-cc-nowait-abort" => {
        /// The build's concurrency-control policy: `NoWaitAbort`, under
        /// `transaction-cc-nowait-abort`. The other arms select `LockBased`
        /// (the default), `OptimisticValidation`, `StrictTwoPhaseLocking`,
        /// `TimestampOrdering`, `WaitDie` or `WoundWait`.
        pub(crate) type SelectedConcurrencyControl = no_wait_abort::NoWaitAbort;
    }
    feature = "transaction-cc-optimistic-validation" => {
        /// The build's concurrency-control policy: `OptimisticValidation`,
        /// under `transaction-cc-optimistic-validation`. The other arms select
        /// `LockBased` (the default), `NoWaitAbort`, `StrictTwoPhaseLocking`,
        /// `TimestampOrdering`, `WaitDie` or `WoundWait`.
        pub(crate) type SelectedConcurrencyControl = optimistic_validation::OptimisticValidation;
    }
    feature = "transaction-cc-strict-2pl" => {
        /// The build's concurrency-control policy: `StrictTwoPhaseLocking`,
        /// under `transaction-cc-strict-2pl`. The other arms select `LockBased`
        /// (the default), `NoWaitAbort`, `OptimisticValidation`,
        /// `TimestampOrdering`, `WaitDie` or `WoundWait`.
        pub(crate) type SelectedConcurrencyControl = strict_2pl::StrictTwoPhaseLocking;
    }
    feature = "transaction-cc-timestamp-ordering" => {
        /// The build's concurrency-control policy: `TimestampOrdering`, under
        /// `transaction-cc-timestamp-ordering`. The other arms select
        /// `LockBased` (the default), `NoWaitAbort`, `OptimisticValidation`,
        /// `StrictTwoPhaseLocking`, `WaitDie` or `WoundWait`.
        pub(crate) type SelectedConcurrencyControl = timestamp_ordering::TimestampOrdering;
    }
    feature = "transaction-cc-wait-die" => {
        /// The build's concurrency-control policy: `WaitDie`, under
        /// `transaction-cc-wait-die`. The other arms select `LockBased` (the
        /// default), `NoWaitAbort`, `OptimisticValidation`,
        /// `StrictTwoPhaseLocking`, `TimestampOrdering` or `WoundWait`.
        pub(crate) type SelectedConcurrencyControl = wait_die::WaitDie;
    }
    feature = "transaction-cc-wound-wait" => {
        /// The build's concurrency-control policy: `WoundWait`, under
        /// `transaction-cc-wound-wait`. The other arms select `LockBased` (the
        /// default), `NoWaitAbort`, `OptimisticValidation`,
        /// `StrictTwoPhaseLocking`, `TimestampOrdering` or `WaitDie`.
        pub(crate) type SelectedConcurrencyControl = wound_wait::WoundWait;
    }
    _ => {
        compile_error!(
            "transaction requires one transaction concurrency-control feature: \
             transaction-cc-lockbased, transaction-cc-nowait-abort, transaction-cc-wound-wait, \
             transaction-cc-wait-die, transaction-cc-strict-2pl, \
             transaction-cc-optimistic-validation or transaction-cc-timestamp-ordering"
        );
    }
}

type TransactionTimestamp = TransactionId;

fn timestamp_for_transaction(transaction: TransactionId) -> TransactionTimestamp {
    transaction
}

#[allow(dead_code, reason = "not every policy build uses it")]
fn is_older(requester: TransactionId, owner: TransactionId) -> bool {
    timestamp_for_transaction(requester) < timestamp_for_transaction(owner)
}

/// Timestamps for the waiting policies (wait-die, wound-wait).
///
/// A transaction attempt has a unique `TransactionId`, but its priority is
/// its timestamp: the id of the first attempt of the same logical
/// transaction. A transaction aborted by a concurrency-control conflict
/// restarts with its original timestamp (`TransactionState` remembers it), so
/// it ages until it is the oldest and can no longer be killed. That is what
/// makes wait-die and wound-wait starvation-free.
///
/// One registry is shared by every shard of a concurrency-control domain (a
/// shared region runtime, or one local `ConcurrencyControlState`). It also
/// records the thread each attempt runs on: a waiter must not block on a
/// holder that runs on its own thread.
#[derive(Debug, Default)]
pub(crate) struct TransactionTimestamps {
    entries: std::sync::Mutex<BTreeMap<TransactionId, TimestampEntry>>,
}

#[derive(Clone, Copy, Debug)]
struct TimestampEntry {
    timestamp: TransactionId,
    thread: std::thread::ThreadId,
}

impl TransactionTimestamps {
    fn entries(&self) -> std::sync::MutexGuard<'_, BTreeMap<TransactionId, TimestampEntry>> {
        // The map holds plain values; a panic elsewhere cannot leave it torn.
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Registers an attempt on the current thread with `timestamp` (its own
    /// id for a first attempt, the original timestamp for a restart).
    pub(crate) fn register(&self, transaction: TransactionId, timestamp: TransactionId) {
        self.entries().insert(
            transaction,
            TimestampEntry {
                timestamp,
                thread: std::thread::current().id(),
            },
        );
    }

    pub(crate) fn unregister(&self, transaction: TransactionId) {
        self.entries().remove(&transaction);
    }

    /// The priority timestamp; an unregistered attempt is its own timestamp.
    pub(crate) fn timestamp(&self, transaction: TransactionId) -> TransactionId {
        self.entries()
            .get(&transaction)
            .map_or(transaction, |entry| entry.timestamp)
    }

    /// The thread a registered attempt runs on.
    pub(crate) fn thread(&self, transaction: TransactionId) -> Option<std::thread::ThreadId> {
        self.entries().get(&transaction).map(|entry| entry.thread)
    }

    /// Whether another registered attempt runs on `transaction`'s thread.
    /// Blocking would then stall that attempt, which nothing else can run,
    /// so a waiter in this position aborts instead (this includes a holder on
    /// the same thread).
    pub(crate) fn shares_thread(&self, transaction: TransactionId) -> bool {
        let entries = self.entries();
        let Some(thread) = entries.get(&transaction).map(|entry| entry.thread) else {
            return true;
        };
        entries
            .iter()
            .any(|(other, entry)| *other != transaction && entry.thread == thread)
    }

    /// Whether `requester` has priority over `holder`. Timestamps of live
    /// attempts are unique (a restart begins only after its previous attempt
    /// is released); the id breaks a tie defensively.
    pub(crate) fn is_older(&self, requester: TransactionId, holder: TransactionId) -> bool {
        let entries = self.entries();
        let stamp = |transaction: TransactionId| {
            (
                entries
                    .get(&transaction)
                    .map_or(transaction, |entry| entry.timestamp),
                transaction,
            )
        };
        stamp(requester) < stamp(holder)
    }

    #[cfg(test)]
    pub(crate) fn len_for_test(&self) -> usize {
        self.entries().len()
    }
}

/// Whether the selected policy resolves conflicts by waiting (wait-die,
/// wound-wait). Only these block on `TransactionConflictAction::WouldWait`
/// and keep timestamps across restarts.
pub(crate) const SELECTED_POLICY_WAITS: bool =
    <SelectedConcurrencyControl as ConcurrencyControl>::WAITS;

// The public enum mirrors the facts the compatibility matrix reads, for
// policies that are not compiled in; the selected policy's type agrees.
const _: () = {
    type Selected = SelectedConcurrencyControl;
    let kind = <Selected as ConcurrencyControl>::KIND;
    assert!(
        <Selected as ConcurrencyControl>::READS_EXCLUDE_COMMITTER
            == kind.reads_exclude_committer()
    );
    assert!(
        <Selected as ConcurrencyControl>::HOLDS_WRITES_THROUGH_PUBLISH
            == kind.holds_writes_through_publish()
    );
    assert!(
        <Selected as ConcurrencyControl>::CERTIFIES_COMMITS == kind.certifies_commits()
    );
    assert!(
        <Selected as ConcurrencyControl>::VALIDATES_READ_VERSIONS
            == kind.validates_read_versions()
    );
    assert!(
        <Selected as ConcurrencyControl>::READS_REFUSE_OLDER_WRITERS
            == kind.reads_refuse_older_writers()
    );
};

const MULTIVERSION: bool = <super::visibility::SelectedVisibility as super::visibility::Visibility>::MULTIVERSION;

// ---- Derived facts of this build: concurrency control x visibility --------

/// A single-version commit takes a certification permit: the build is not
/// MVCC (an MVCC commit certifies through `acquire_mvcc_certification`) and
/// the selected policy certifies its commits.
pub(crate) const SINGLE_VERSION_CERTIFICATION: bool =
    !MULTIVERSION && SELECTED_POLICY_CERTIFIES_COMMITS;

/// Some commit of this build certifies through the domain's certification
/// authority: every MVCC commit, or a single-version commit of a certifying
/// policy. Only then is the authority quarantined and reset by recovery.
pub(crate) const CERTIFICATION_AUTHORITY: bool = MULTIVERSION || SELECTED_POLICY_CERTIFIES_COMMITS;

/// `CERTIFIES_COMMITS` of the selected policy.
pub(crate) const SELECTED_POLICY_CERTIFIES_COMMITS: bool =
    <SelectedConcurrencyControl as ConcurrencyControl>::CERTIFIES_COMMITS;

/// `VALIDATES_READ_VERSIONS` of the selected policy.
pub(crate) const SELECTED_POLICY_VALIDATES_READ_VERSIONS: bool =
    <SelectedConcurrencyControl as ConcurrencyControl>::VALIDATES_READ_VERSIONS;

// Each constant equals the feature expression it replaces, in every build.
const _: () =
    assert!(SELECTED_POLICY_CERTIFIES_COMMITS == !cfg!(feature = "transaction-cc-strict-2pl"));
const _: () = assert!(
    SELECTED_POLICY_VALIDATES_READ_VERSIONS
        == cfg!(any(
            feature = "transaction-cc-optimistic-validation",
            feature = "transaction-cc-timestamp-ordering"
        ))
);
const _: () = assert!(
    SINGLE_VERSION_CERTIFICATION
        == cfg!(all(
            not(feature = "transaction-mvcc"),
            not(feature = "transaction-cc-strict-2pl")
        ))
);
const _: () = assert!(
    CERTIFICATION_AUTHORITY
        == cfg!(any(
            not(feature = "transaction-cc-strict-2pl"),
            feature = "transaction-mvcc"
        ))
);

#[cfg(test)]
fn is_younger(requester: TransactionId, owner: TransactionId) -> bool {
    timestamp_for_transaction(requester) > timestamp_for_transaction(owner)
}

#[cfg(test)]
pub(crate) fn timestamp_for_transaction_for_test(
    transaction: TransactionId,
) -> TransactionTimestamp {
    timestamp_for_transaction(transaction)
}

#[cfg(test)]
pub(crate) fn is_older_for_test(requester: TransactionId, owner: TransactionId) -> bool {
    is_older(requester, owner)
}

#[cfg(test)]
pub(crate) fn is_younger_for_test(requester: TransactionId, owner: TransactionId) -> bool {
    is_younger(requester, owner)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TransactionConflictAction {
    Continue,
    AbortOther(TransactionId),
    WouldWait(TransactionId),
}

impl TransactionConflictAction {
    pub(crate) fn aborted_transaction(self) -> Option<TransactionId> {
        match self {
            Self::AbortOther(transaction) => Some(transaction),
            Self::Continue | Self::WouldWait(_) => None,
        }
    }

    pub(crate) fn would_wait_owner(self) -> Option<TransactionId> {
        match self {
            Self::WouldWait(owner) => Some(owner),
            Self::Continue | Self::AbortOther(_) => None,
        }
    }
}

#[allow(dead_code, reason = "not every policy build uses it")]
fn action_from_aborted_transaction(aborted: Option<TransactionId>) -> TransactionConflictAction {
    match aborted {
        Some(transaction) => TransactionConflictAction::AbortOther(transaction),
        None => TransactionConflictAction::Continue,
    }
}

/// A concurrency-control policy: decides whether a transaction may read or
/// write a granule, what happens on a conflict, and whether the versions a
/// transaction saw still hold at commit.
///
/// A policy owns no data values. It keeps owners, readers, recorded versions
/// and timestamps per granule, and every version it compares is computed by
/// the caller (`TransactionState::current_version_for_granule`); a policy
/// never reads storage. One instance holds one lock domain: a local
/// `ConcurrencyControlStateG`, or one of the 64 shards of a shared region's
/// lock authority (`region_runtime/lock_authority.rs`), each of which sees
/// only its own granules. Every method runs with exclusive access to its
/// domain (the shard's lock, or the owning `TransactionState` borrowed
/// mutably), so an implementation needs no interior locking and must not block:
/// waiting is the caller's job (`TransactionConflictAction::WouldWait`).
/// Commits of overlapping read and write sets are made atomic by the shared
/// certification authority (`optimistic_certification.rs`), not by the
/// policy.
///
/// Implemented by `LockBased`, `NoWaitAbort`, `WoundWait`, `WaitDie`,
/// `StrictTwoPhaseLocking`, `OptimisticValidation` and `TimestampOrdering`,
/// one per `transaction-cc-*` feature; [`SelectedConcurrencyControl`] names
/// the build's. Outside unit tests [`ConcurrencyControlStateG`] calls the
/// methods, always through this trait
/// (`<SelectedConcurrencyControl as ConcurrencyControl>::<member>`, static
/// dispatch; its `policy` field is private), and the only other production
/// call is a wounding policy's own `self.release_transaction(victim)`
/// (`LockBased`, `WoundWait`), which resolves to the trait member because no
/// policy has an inherent method of that name. The facade's domains are the
/// state's local domain
/// (`TransactionComponents::ConcurrencyControl`) and each of the 64 shards
/// of a shared region's lock authority (`lock_authority::SHARDS`), which
/// `TransactionState` drives on read, write, commit validation and release.
/// The constants are read at compile time by the compatibility matrix
/// (`components/compatibility.rs`), the derived facts of this file
/// (`SELECTED_POLICY_*`, `SINGLE_VERSION_CERTIFICATION`,
/// `CERTIFICATION_AUTHORITY`) and the commit paths. M01 1.2 to 1.4.
///
/// # Implementing
///
/// Provide a `Default + Debug` struct in its own
/// `concurrency/<name>.rs`, declared once under its `transaction-cc-<name>`
/// feature and named by `SelectedConcurrencyControl`; add a
/// `TransactionConcurrencyPolicy` variant for `KIND`. State
/// `READS_EXCLUDE_COMMITTER` and `CERTIFIES_COMMITS` (and
/// `READS_REFUSE_OLDER_WRITERS` if reads refuse older writers), and the
/// matching `const fn` mirrors on `TransactionConcurrencyPolicy` (`config.rs`);
/// the const asserts below check that the two agree. A policy that waits
/// (returns `WouldWait`) states `WAITS = true`; the default is `false`.
/// `HOLDS_WRITES_THROUGH_PUBLISH` and `VALIDATES_READ_VERSIONS` are derived;
/// override one only if the policy really differs, and keep its mirror in
/// step. Refuse with `bail!` messages that start with
/// `"transaction read conflict"` or `"transaction write conflict"`, which
/// `transaction_error_is_conflict` (`mod.rs`) classifies as retryable; any
/// other error is a hard failure. A policy with no exclusive owner returns
/// `None` from `owner_for_granule` and relies on version validation at commit.
/// Write each member's body in the trait impl: the facade calls the trait
/// members, so an inherent method of the same name would never be reached
/// from it. Checklist: component manual M01 1.9.1.
pub(crate) trait ConcurrencyControl {
    /// The public [`TransactionConcurrencyPolicy`] variant this
    /// implementation stands for. Read through
    /// `TransactionConcurrencyPolicy::default_for_build` (`config.rs`), which
    /// `TransactionBuildComponents::compiled` reports and
    /// `ensure_compiled_for_build` compares a requested policy with; the
    /// const asserts in this file check the variant's `const fn` mirrors
    /// against this type's constants.
    const KIND: TransactionConcurrencyPolicy;
    /// The policy resolves conflicts by waiting (wait-die, wound-wait): only
    /// these block on `TransactionConflictAction::WouldWait` and keep
    /// timestamps across restarts. Default `false`; a policy that returns
    /// `WouldWait` states `true` (otherwise the runtime turns the wait into
    /// an abort).
    const WAITS: bool = false;
    /// A read of a granule is excluded by a committer's write ownership, so it
    /// never observes the granule between a commit's first and last write
    /// (the lock-based policies). Optimistic validation and timestamp ordering
    /// read without excluding a committer and validate afterwards; their
    /// reads of an in-place home are validated by the home version store
    /// instead (`version_store::VALIDATED_HOME_READS`, matrix rule 3).
    const READS_EXCLUDE_COMMITTER: bool;
    /// A single-version commit takes a certification permit over its whole
    /// read and write set (`OptimisticCertificationAuthority`) before it
    /// revalidates its versions, and holds it through publish, so two commits
    /// whose sets overlap cannot both validate (no write skew). Every policy
    /// but strict 2PL certifies: strict 2PL holds its read and write locks to
    /// the end of the transaction, so no other commit can change what it read.
    /// MVCC commits always certify, whatever the policy.
    const CERTIFIES_COMMITS: bool;
    /// A commit's write set is held exclusively from before its first home
    /// write (or in-place registration) until after it is published, so the
    /// commit order of a granule equals its publish order (under MVCC, its
    /// stamp order: R10). Either mechanism gives it: the policy's own write
    /// locks, held to the release after publish (`READS_EXCLUDE_COMMITTER`
    /// policies), or the certification permit, exclusive on the write set and
    /// released after the version bump or the MVCC stamp
    /// (`CERTIFIES_COMMITS`; every MVCC commit takes one too). Every policy
    /// today states it; a policy with neither would fail matrix rule 3.
    const HOLDS_WRITES_THROUGH_PUBLISH: bool =
        Self::READS_EXCLUDE_COMMITTER || Self::CERTIFIES_COMMITS;
    /// A read does not exclude a committer (`!READS_EXCLUDE_COMMITTER`), so a
    /// conflicting commit is found only by comparing versions at commit. In a
    /// shared region every granule's version, a tmemory granule's included,
    /// then comes from the region's shared counter and every committed granule
    /// bumps it; the lock-based policies leave tmemory to the local version.
    const VALIDATES_READ_VERSIONS: bool = !Self::READS_EXCLUDE_COMMITTER;
    /// A read the policy sees (every first read under single-version; under
    /// MVCC only reads of unversioned granules, the others are served by the
    /// snapshot) records a read timestamp on the granule, and a later write by
    /// a transaction older than the newest reader is refused (basic
    /// timestamp ordering's write rule). The policy has no aging: a writer
    /// whose begin-to-write window is longer than the spacing of other
    /// transactions' reads of the same granule can be refused on every
    /// restart, i.e. writer starvation is a known liveness limit, never a
    /// safety one (M01 1.11 item 12). Read only by tests, which space their
    /// reader loops by it.
    const READS_REFUSE_OLDER_WRITERS: bool = false;

    /// Admit `transaction` to read `granule`, whose version is now
    /// `current_version`.
    ///
    /// Called on the first read of a granule in a transaction (single-version)
    /// or on a read of an unversioned granule (MVCC: `VolatileObject`, `TData`,
    /// `TElem`), from `TransactionState`'s granule acquisition. `Ok(Continue)`
    /// grants the read and records `current_version` for
    /// `(transaction, granule)`; a repeat call with the same version must be a
    /// no-op, and one with a different version must fail with a read-version
    /// conflict. `Ok(AbortOther(victim))` wounds an owner: the policy has
    /// already dropped the victim's state in this instance and the caller
    /// releases it everywhere; a non-waiting policy must have granted the
    /// read as well, since the caller does not retry it. `Ok(WouldWait(holder))`
    /// (waiting policies only, `WAITS`) asks the caller to wait for `holder`
    /// and retry. On `WouldWait` or `Err` no lock, owner or version may be
    /// recorded; a waiting policy may queue the request (so that a younger
    /// requester does not overtake it), and `release_transaction` drops it.
    fn acquire_granule_read(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction>;

    /// Admit `transaction` to write `granule`, whose version is now
    /// `current_version`.
    ///
    /// Called before the first write of a granule in a transaction (both
    /// visibilities). If the transaction recorded a different read version
    /// for the granule, the policy must refuse that changed read either here
    /// or in `validate_read` at commit; which one is the policy's choice
    /// (component manual M01 1.2 lists it per policy). On `Ok(Continue)` the
    /// policy must afterwards answer `validate_write` for this pair:
    /// owner-based policies record the owner, ownerless ones the write
    /// version. The actions mean what they mean for `acquire_granule_read`.
    ///
    /// A write grant is not a read. For a granule the transaction has not
    /// read (a blind write) the policy may record `current_version` as a read
    /// version or not: strict 2PL and the lock-table policies (wait-die,
    /// wound-wait) do, since their tables count a writer as a reader;
    /// `LockBased` and `NoWaitAbort` do not; the ownerless policies record
    /// only the write version. No validation of the blind write depends on
    /// it: an owner-based policy holds the write lock until release, so no
    /// commit changes the granule after the grant, and `validate_read` and
    /// `validate_write` at an unchanged version pass either way. A record
    /// adds one check: it refuses the commit when another commit landed
    /// between the caller's version sample and the grant (conservative; the
    /// blind writer read nothing, so admitting it is serializable too).
    /// Either way `refresh_read_version` must not create a record for it.
    /// Contract test: `tests/cc/blind_write.rs`, every policy build.
    fn acquire_granule_write(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction>;

    /// Check at commit that a read of `granule` by `transaction` still holds:
    /// the granule's version is now `current_version`.
    ///
    /// Called at commit, before the commit is applied. A single-version
    /// commit calls it for each read granule after its certification permit
    /// is taken (under strict 2PL, with its locks held instead); an MVCC
    /// commit calls it only for its unversioned reads (`TData`, `TElem`),
    /// before it takes its permit (`validate_mvcc_unversioned_reads`,
    /// `vm/libcalls/mvcc_commit.rs`). Fails with a read conflict if another transaction
    /// owns the granule (owner-based policies) or the recorded read version
    /// differs from `current_version`; a granule with no recorded version
    /// passes. Must not change any state.
    fn validate_read(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()>;

    /// Check at commit that `transaction` may still publish its write of
    /// `granule`, whose version is now `current_version`.
    ///
    /// Called for each written granule at commit: by a single-version commit
    /// after certification, like `validate_read`; by an MVCC commit before
    /// it takes its certification permit. Owner-based policies require that `transaction` still
    /// owns the granule (they may ignore `current_version`); ownerless
    /// policies require the recorded write version to equal it. Must not
    /// change any state.
    fn validate_write(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()>;

    /// Overwrite the read version recorded for `(transaction, granule)` with
    /// `current_version`.
    ///
    /// Called after an acquisition that wounded another transaction
    /// (`AbortOther`) and is the requester's first access to the granule
    /// (`TransactionState::refresh_first_read_version_after_wound`, from
    /// `acquire_granule_read`/`_write` and the waiting retry loop), with the
    /// version sampled after the wound, so the requester's record matches
    /// what it reads next. A wounded transaction's own cleanup does not
    /// change versions (`TransactionState::bump_aborted_write_granules`),
    /// and a record of an earlier read is never refreshed. Must change an
    /// existing record only and never create one.
    fn refresh_read_version(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    );

    /// Drop every owner, reader, lock and per-transaction version entry of
    /// `transaction` in this instance.
    ///
    /// Called when the transaction ends (commit, abort, conflict abort, wound),
    /// by the shared lock authority on every shard the transaction touched,
    /// and by a wounding policy itself on its victim. Must be idempotent and
    /// must not fail. Per-granule history that outlives a transaction (the
    /// timestamps of timestamp ordering) may stay.
    fn release_transaction(&mut self, transaction: TransactionId);

    /// The exclusive owner (writer) of `granule`, if any.
    ///
    /// The shared runtime uses it to refuse (or, for waiting policies, wait
    /// for) a holder that has begun its terminal commit
    /// (`check_terminal_owner_conflict`) and, through the default
    /// `conflicting_holders`, to take the single-shard fast path. Ownerless
    /// policies (optimistic validation, timestamp ordering) return `None`.
    fn owner_for_granule(&self, granule: GranuleId) -> Option<TransactionId>;

    /// Every other transaction whose lock conflicts with `transaction`
    /// reading (`is_write == false`) or writing `granule`. The runtime uses it
    /// to take the single-shard fast path only when there is none, and to
    /// refuse to wound a holder that has begun its terminal commit. Policies
    /// without read locks conflict only with the writer, which the default
    /// returns from `owner_for_granule`; wait-die and wound-wait, whose lock
    /// table keeps read locks, override it (`lock_table.rs`, `holders`).
    /// Strict 2PL keeps the default although it has read locks: it never
    /// wounds or waits, so a write against foreign readers that takes the
    /// single-shard path is refused there all the same.
    fn conflicting_holders(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        _is_write: bool,
    ) -> Vec<TransactionId> {
        self.owner_for_granule(granule)
            .filter(|owner| *owner != transaction)
            .into_iter()
            .collect()
    }

    /// Share one timestamp registry among a domain's shards. Called once on
    /// each fresh policy instance, by `ConcurrencyControlStateG::default` and
    /// `ConcurrencyControlState::sharing_certification` (one per lock
    /// authority shard), before any other method. Only the waiting policies
    /// consult it (`WAITS`): wait-die and wound-wait override it and keep the
    /// `Arc`; the default drops it.
    fn attach_transaction_timestamps(&mut self, _timestamps: Arc<TransactionTimestamps>) {}

    /// The granules `transaction` holds a recorded read of in this instance.
    ///
    /// Read only by the local (unshared) lock domain, to list the reads to
    /// validate at commit (`TransactionState::active_read_granules`). The
    /// shared runtime and MVCC keep footprints in the transaction state
    /// instead, since each shard sees only its own granules. Must include
    /// every granule `validate_read` would check.
    fn read_granules_for_transaction(&self, transaction: TransactionId) -> Vec<GranuleId>;

    /// Test hook: the granules `transaction` holds write permission for in
    /// this instance (owned granules, or recorded write versions for
    /// ownerless policies). Read only by tests (directly and through the lock
    /// authority's test footprint); commit validation iterates the state's
    /// own write set.
    #[cfg(test)]
    fn write_granules_for_transaction(&self, transaction: TransactionId) -> Vec<GranuleId>;

    /// Note that `transaction` committed, before it is released.
    ///
    /// Called once per lock domain after the commit is applied and its
    /// versions bumped (`TransactionState::finish_commit_after_policy_hook`;
    /// in a shared runtime once per touched shard), and before
    /// `release_transaction`, so the transaction's entries are still present.
    /// Policies whose state advances only on commit use it: timestamp
    /// ordering raises each written granule's write timestamp here. An `Err`
    /// fails the commit call after the commit is durable; the default does
    /// nothing. Overridden by timestamp ordering and by `LockBased`, whose
    /// override only feeds its test hooks (`#[cfg(test)]` body).
    fn commit_transaction_result(&mut self, _transaction: TransactionId) -> Result<()> {
        Ok(())
    }

    /// Test hook: remove the exclusive owner of `granule` and return it,
    /// simulating a lost write permission (the permission model in
    /// `tests.rs`). Owner-based policies implement it; the default (`None`)
    /// fits ownerless policies, which implement
    /// `remove_write_version_for_test` instead.
    #[cfg(test)]
    fn remove_owner_for_granule_for_test(&mut self, _granule: GranuleId) -> Option<TransactionId> {
        None
    }

    /// Test hook: remove the write version recorded for
    /// `(transaction, granule)` and say whether one existed, simulating a lost
    /// write permission for an ownerless policy (optimistic validation,
    /// timestamp ordering). The default records nothing and returns `false`.
    #[cfg(test)]
    fn remove_write_version_for_test(
        &mut self,
        _transaction: TransactionId,
        _granule: GranuleId,
    ) -> bool {
        false
    }

    /// Test hook: the transactions `commit_transaction_result` has seen, if
    /// the policy records them (`LockBased` only); `None` otherwise. Tests use
    /// it to check that the commit path calls the policy hook once per
    /// committed transaction and never for an aborted one.
    #[cfg(test)]
    fn committed_transactions_for_test(&self) -> Option<BTreeSet<TransactionId>> {
        None
    }

    /// Test hook: make the next `commit_transaction_result` fail once, to test
    /// the commit path's handling of a post-apply policy failure
    /// (`LockBased` only; the default does nothing).
    #[cfg(test)]
    fn fail_commit_transaction_once_for_test(&mut self) {}
}

/// One lock domain of policy `C`: the policy's lock state, the timestamp
/// registry its shards share, and the commit certification authority. The
/// transaction state's local domain is one; each of the 64 granule shards of
/// a shared region's lock authority is another. Production code names it
/// only through `ConcurrencyControlState` (`C = SelectedConcurrencyControl`).
#[derive(Debug)]
pub(crate) struct ConcurrencyControlStateG<C> {
    /// The policy's lock state for this domain's granules. Private: every
    /// call goes through the forwards below, which call it through
    /// `ConcurrencyControl`.
    policy: C,
    /// The priority-timestamp registry, attached to `policy` at construction
    /// and shared by every shard `sharing_certification` builds from this
    /// domain. Only the waiting policies read it; the local state registers
    /// and unregisters its attempts here when `SELECTED_POLICY_WAITS`.
    timestamps: Arc<TransactionTimestamps>,
    /// The authority commits of this domain take certification permits from
    /// (`acquire_optimistic_certification`, `acquire_mvcc_certification`);
    /// shared by every shard of one lock authority. Never used when
    /// `CERTIFICATION_AUTHORITY` is false (strict 2PL without MVCC).
    commit_certification: Arc<OptimisticCertificationAuthority>,
}

/// The lock domain of the build's policy: `ConcurrencyControlStateG` of
/// `SelectedConcurrencyControl`. It forwards to the policy (and, in test
/// builds, implements `ConcurrencyControl` the same way), and adds the
/// domain's timestamp registry and certification authority.
///
/// **Selected by:** `SelectedConcurrencyControl` (exactly one
/// `transaction-cc-*` feature); one facade serves every policy. The
/// transaction state holds `ConcurrencyControlStateG<K::ConcurrencyControl>`,
/// which `BuildComponents` makes this alias; each granule shard of a shared
/// region's lock authority holds one (`GranuleShard::concurrency`), built by
/// `sharing_certification` from one template.
///
/// **Compared with siblings:** not a policy and without siblings: it decides
/// nothing. Production code calls its inherent forwards, and each forward
/// calls the policy through the trait
/// (`<SelectedConcurrencyControl as ConcurrencyControl>::<member>`), commit
/// validation (`validate_read`, `validate_write`) and `refresh_read_version`
/// included, so a policy's trait impl is its only implementation of a member.
/// The facade's own trait impl is `#[cfg(test)]`: only the contract test
/// (`tests.rs`, `assert_contract`) calls it through the trait, and there it
/// states the policy's constants and forwards every member, test hooks and
/// `attach_transaction_timestamps` included.
///
/// **State:** a local domain owns its policy, registry and authority. The
/// shards of one lock authority each own a policy (each sees only its own
/// granules) and share one registry and one authority.
///
/// **Hot path:** each forward is a statically dispatched trait call into the
/// policy (no `dyn`), with no lock of its own. On the default path (local
/// domain, `LockBased`) the caller borrows the transaction state mutably; in
/// a shared region it holds the granule shard's mutex. A commit's
/// certification permit locks the authority's shards that its read and write
/// sets hash to.
///
/// Manual: M01 1.2 (Interface: `ConcurrencyControl`, the facade).
pub(crate) type ConcurrencyControlState = ConcurrencyControlStateG<SelectedConcurrencyControl>;

impl<C: ConcurrencyControl + Default> Default for ConcurrencyControlStateG<C> {
    fn default() -> Self {
        let timestamps = Arc::new(TransactionTimestamps::default());
        let mut policy = C::default();
        policy.attach_transaction_timestamps(timestamps.clone());
        Self {
            policy,
            timestamps,
            commit_certification: Default::default(),
        }
    }
}

impl ConcurrencyControlState {
    /// The timestamp registry this domain's shards share.
    pub(crate) fn timestamps(&self) -> &Arc<TransactionTimestamps> {
        &self.timestamps
    }

    pub(crate) fn conflicting_holders(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        is_write: bool,
    ) -> Vec<TransactionId> {
        <SelectedConcurrencyControl as ConcurrencyControl>::conflicting_holders(
            &self.policy,
            transaction,
            granule,
            is_write,
        )
    }

    /// Test-only: the default state, after checking that `policy` is the
    /// compiled one.
    #[cfg(test)]
    pub(crate) fn for_config(policy: TransactionConcurrencyPolicy) -> Result<Self> {
        policy.ensure_compiled_for_build()?;
        Ok(Self::default())
    }

    /// Empty policy state for another shard of the same authority: every shard
    /// certifies commits through one certification authority.
    pub(crate) fn sharing_certification(&self) -> Self {
        let mut policy = SelectedConcurrencyControl::default();
        <SelectedConcurrencyControl as ConcurrencyControl>::attach_transaction_timestamps(
            &mut policy,
            self.timestamps.clone(),
        );
        Self {
            policy,
            timestamps: self.timestamps.clone(),
            commit_certification: self.commit_certification.clone(),
        }
    }

    pub(crate) fn acquire_granule_read(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        <SelectedConcurrencyControl as ConcurrencyControl>::acquire_granule_read(
            &mut self.policy,
            transaction,
            granule,
            current_version,
        )
    }

    pub(crate) fn acquire_granule_write(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        <SelectedConcurrencyControl as ConcurrencyControl>::acquire_granule_write(
            &mut self.policy,
            transaction,
            granule,
            current_version,
        )
    }

    pub(crate) fn validate_read(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        <SelectedConcurrencyControl as ConcurrencyControl>::validate_read(
            &self.policy,
            transaction,
            granule,
            current_version,
        )
    }

    pub(crate) fn validate_write(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        <SelectedConcurrencyControl as ConcurrencyControl>::validate_write(
            &self.policy,
            transaction,
            granule,
            current_version,
        )
    }

    pub(crate) fn refresh_read_version(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) {
        <SelectedConcurrencyControl as ConcurrencyControl>::refresh_read_version(
            &mut self.policy,
            transaction,
            granule,
            current_version,
        );
    }

    pub(crate) fn release_transaction(&mut self, transaction: TransactionId) {
        <SelectedConcurrencyControl as ConcurrencyControl>::release_transaction(
            &mut self.policy,
            transaction,
        );
    }

    pub(crate) fn owner_for_granule(&self, granule: GranuleId) -> Option<TransactionId> {
        <SelectedConcurrencyControl as ConcurrencyControl>::owner_for_granule(&self.policy, granule)
    }

    pub(crate) fn read_granules_for_transaction(
        &self,
        transaction: TransactionId,
    ) -> Vec<GranuleId> {
        <SelectedConcurrencyControl as ConcurrencyControl>::read_granules_for_transaction(
            &self.policy,
            transaction,
        )
    }

    #[cfg(test)]
    pub(crate) fn write_granules_for_transaction(
        &self,
        transaction: TransactionId,
    ) -> Vec<GranuleId> {
        <SelectedConcurrencyControl as ConcurrencyControl>::write_granules_for_transaction(
            &self.policy,
            transaction,
        )
    }

    pub(crate) fn commit_transaction_result(&mut self, transaction: TransactionId) -> Result<()> {
        <SelectedConcurrencyControl as ConcurrencyControl>::commit_transaction_result(
            &mut self.policy,
            transaction,
        )
    }

    pub(crate) fn acquire_optimistic_certification(
        &self,
        transaction: TransactionId,
        reads: &BTreeSet<GranuleId>,
        writes: &BTreeSet<GranuleId>,
    ) -> Result<OptimisticCertificationPermit> {
        self.commit_certification
            .acquire(transaction, reads, writes)
    }

    pub(super) fn optimistic_certification_authority(
        &self,
    ) -> Arc<OptimisticCertificationAuthority> {
        self.commit_certification.clone()
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn acquire_mvcc_certification(
        &self,
        transaction: TransactionId,
        reads: &BTreeSet<GranuleId>,
        writes: &BTreeSet<GranuleId>,
    ) -> Result<MvccCertificationPermit> {
        self.commit_certification
            .acquire(transaction, reads, writes)
    }

    #[cfg(test)]
    pub(crate) fn remove_owner_for_granule_for_test(
        &mut self,
        granule: GranuleId,
    ) -> Option<TransactionId> {
        <SelectedConcurrencyControl as ConcurrencyControl>::remove_owner_for_granule_for_test(
            &mut self.policy,
            granule,
        )
    }

    #[cfg(test)]
    pub(crate) fn remove_write_version_for_test(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
    ) -> bool {
        <SelectedConcurrencyControl as ConcurrencyControl>::remove_write_version_for_test(
            &mut self.policy,
            transaction,
            granule,
        )
    }

    #[cfg(test)]
    pub(crate) fn committed_transactions_for_test(&self) -> Option<BTreeSet<TransactionId>> {
        <SelectedConcurrencyControl as ConcurrencyControl>::committed_transactions_for_test(
            &self.policy,
        )
    }

    #[cfg(test)]
    pub(crate) fn fail_commit_transaction_once_for_test(&mut self) {
        <SelectedConcurrencyControl as ConcurrencyControl>::fail_commit_transaction_once_for_test(
            &mut self.policy,
        );
    }
}

/// The facade as a `ConcurrencyControl` itself, for the contract test
/// (`tests.rs`, `assert_contract`), the only code that reaches it; production
/// code calls the facade's inherent methods. It forwards every member to the
/// policy's trait impl, so the facade answers the contract exactly as its
/// policy does.
#[cfg(test)]
impl ConcurrencyControl for ConcurrencyControlState {
    const KIND: TransactionConcurrencyPolicy = <SelectedConcurrencyControl as ConcurrencyControl>::KIND;
    const WAITS: bool = <SelectedConcurrencyControl as ConcurrencyControl>::WAITS;
    const READS_EXCLUDE_COMMITTER: bool =
        <SelectedConcurrencyControl as ConcurrencyControl>::READS_EXCLUDE_COMMITTER;
    const CERTIFIES_COMMITS: bool =
        <SelectedConcurrencyControl as ConcurrencyControl>::CERTIFIES_COMMITS;
    const HOLDS_WRITES_THROUGH_PUBLISH: bool =
        <SelectedConcurrencyControl as ConcurrencyControl>::HOLDS_WRITES_THROUGH_PUBLISH;
    const VALIDATES_READ_VERSIONS: bool =
        <SelectedConcurrencyControl as ConcurrencyControl>::VALIDATES_READ_VERSIONS;
    const READS_REFUSE_OLDER_WRITERS: bool =
        <SelectedConcurrencyControl as ConcurrencyControl>::READS_REFUSE_OLDER_WRITERS;

    fn acquire_granule_read(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        <SelectedConcurrencyControl as ConcurrencyControl>::acquire_granule_read(
            &mut self.policy,
            transaction,
            granule,
            current_version,
        )
    }

    fn acquire_granule_write(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        <SelectedConcurrencyControl as ConcurrencyControl>::acquire_granule_write(
            &mut self.policy,
            transaction,
            granule,
            current_version,
        )
    }

    fn validate_read(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        <SelectedConcurrencyControl as ConcurrencyControl>::validate_read(
            &self.policy,
            transaction,
            granule,
            current_version,
        )
    }

    fn validate_write(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        <SelectedConcurrencyControl as ConcurrencyControl>::validate_write(
            &self.policy,
            transaction,
            granule,
            current_version,
        )
    }

    fn refresh_read_version(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) {
        <SelectedConcurrencyControl as ConcurrencyControl>::refresh_read_version(
            &mut self.policy,
            transaction,
            granule,
            current_version,
        );
    }

    fn release_transaction(&mut self, transaction: TransactionId) {
        <SelectedConcurrencyControl as ConcurrencyControl>::release_transaction(
            &mut self.policy,
            transaction,
        );
    }

    fn owner_for_granule(&self, granule: GranuleId) -> Option<TransactionId> {
        <SelectedConcurrencyControl as ConcurrencyControl>::owner_for_granule(&self.policy, granule)
    }

    fn conflicting_holders(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        is_write: bool,
    ) -> Vec<TransactionId> {
        <SelectedConcurrencyControl as ConcurrencyControl>::conflicting_holders(
            &self.policy,
            transaction,
            granule,
            is_write,
        )
    }

    fn read_granules_for_transaction(&self, transaction: TransactionId) -> Vec<GranuleId> {
        <SelectedConcurrencyControl as ConcurrencyControl>::read_granules_for_transaction(
            &self.policy,
            transaction,
        )
    }

    fn write_granules_for_transaction(&self, transaction: TransactionId) -> Vec<GranuleId> {
        <SelectedConcurrencyControl as ConcurrencyControl>::write_granules_for_transaction(
            &self.policy,
            transaction,
        )
    }

    fn commit_transaction_result(&mut self, transaction: TransactionId) -> Result<()> {
        <SelectedConcurrencyControl as ConcurrencyControl>::commit_transaction_result(
            &mut self.policy,
            transaction,
        )
    }

    /// The domain's registry becomes `timestamps`, for the facade and its
    /// policy alike (the facade attaches its own at construction).
    fn attach_transaction_timestamps(&mut self, timestamps: Arc<TransactionTimestamps>) {
        <SelectedConcurrencyControl as ConcurrencyControl>::attach_transaction_timestamps(
            &mut self.policy,
            timestamps.clone(),
        );
        self.timestamps = timestamps;
    }

    fn remove_owner_for_granule_for_test(&mut self, granule: GranuleId) -> Option<TransactionId> {
        <SelectedConcurrencyControl as ConcurrencyControl>::remove_owner_for_granule_for_test(
            &mut self.policy,
            granule,
        )
    }

    fn remove_write_version_for_test(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
    ) -> bool {
        <SelectedConcurrencyControl as ConcurrencyControl>::remove_write_version_for_test(
            &mut self.policy,
            transaction,
            granule,
        )
    }

    fn committed_transactions_for_test(&self) -> Option<BTreeSet<TransactionId>> {
        <SelectedConcurrencyControl as ConcurrencyControl>::committed_transactions_for_test(
            &self.policy,
        )
    }

    fn fail_commit_transaction_once_for_test(&mut self) {
        <SelectedConcurrencyControl as ConcurrencyControl>::fail_commit_transaction_once_for_test(
            &mut self.policy,
        );
    }
}
