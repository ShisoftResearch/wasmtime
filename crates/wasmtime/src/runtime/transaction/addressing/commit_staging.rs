//! The commit staging of an addressing mode (`Addressing::Commit`).
//!
//! A commit classifies and admits its effects, validates them against the
//! transaction, relocates the references its commit point rewrites,
//! publishes the durable chain of its records and settles the outcome. Which
//! of these steps do anything depends on the mode: offsets stage a physical
//! chain and relocate local handles; the object table has nothing to stage.
//! A mode names its staging as a provided type
//! (`type Commit: CommitStaging<Addressing = Self>`), and the commit pipeline
//! (`vm/libcalls.rs`, `vm/libcalls/single_version_commit.rs`,
//! `vm/libcalls/mvcc_commit.rs`, `state.rs`) calls it through
//! `SelectedCommitStaging`. A mode that stages nothing names the shared
//! [`NoCommitStaging`].

use super::super::ObjectTable;
use super::super::persist::{
    DurableSink, PendingCommitLogEntry, PendingPublication, StreamPublisher,
};
use super::super::region_runtime::TransactionRegionRuntime;
use super::super::state::{PersistentRootDelta, TransactionStateG};
use super::Addressing;
use crate::prelude::*;
use crate::runtime::store::StoreOpaque;
use core::marker::PhantomData;

/// The commit side of an addressing mode: classify, admit and validate a
/// commit, relocate the references its commit point rewrites, publish its
/// records, and settle the outcome.
///
/// The staging names its mode as an associated type, not a trait parameter:
/// a call through `SelectedCommitStaging` then resolves to exactly one impl,
/// although the state each hook takes is a projection of the mode's bundle
/// (with a parameter, `SelectedCommitStaging::prepare_commit(state, ..)`
/// cannot infer which `CommitStaging<A>` is meant).
///
/// Implemented by [`NoCommitStaging`] (the object table: every hook a no-op
/// apart from the ordinary publication) and `DirectCommitStaging`
/// (`addressing/offset.rs`: the direct chain); reached as
/// `SelectedCommitStaging` (`addressing.rs`). Every commit calls the hooks
/// in this order (M02 2.3):
///
/// 1. `preserve_commit_stack_roots`, at the commit entry before promotion
///    (`preserve_transaction_commit_references`, `vm/libcalls.rs`);
/// 2. `prepare_commit`, then `acquire_commit_admission`, after promotion
///    (`prepare_commit_with_admission`), single-version and MVCC alike;
/// 3. `validate_pending_commit` (single-version, at the start of the
///    certified commit) and `validate_commit` once the publications and root
///    delta are staged;
/// 4. per publication batch, `prepare_publication_plan`,
///    `publish_object_publications` and `settle_publication`
///    (`publish_object_publications_before_commit_with_markers`, `state.rs`);
/// 5. at the commit point, `validate_commit` again, `relocation_targets`
///    and, with targets, `publish_relocated` around the commit-point
///    publication (`publish_transaction_commit_authority`), which ends with
///    `after_commit_lp`;
/// 6. `finish_outcome` when the transaction is cleared (`clear_active`, the
///    MVCC record cleanup) or `abort_outcome` on an abort path; and, in the
///    single-version commit, `retain_quarantined_admission` with the
///    admission once the certified commit returned.
///
/// # Implementing
///
/// A mode without commit staging names `NoCommitStaging<Self>` as its
/// `Addressing::Commit`. A mode with staging adds a unit type in its own
/// module (offsets: `DirectCommitStaging`, `addressing/offset.rs`) whose
/// `Addressing` is the mode, names it, and in MVCC builds implements
/// `MvccCommitStaging` for it (`addressing/mvcc.rs`; required through the
/// `Addressing::Commit` bound). Checklist: component manual M04 4.10, step 1.
pub(crate) trait CommitStaging: 'static {
    /// The addressing mode this staging belongs to; its `Addressing::Commit`
    /// names this type back. `A` for `NoCommitStaging<A>`, `PersistentOffset`
    /// for `DirectCommitStaging`. The hooks' state is
    /// `TransactionStateG<<Self::Addressing as Addressing>::Components>`.
    type Addressing: Addressing;
    /// What `prepare_commit` decided, passed by reference to every later
    /// hook of the same commit; carried across commit retries (the MVCC
    /// terminal commit keeps it in its retained state). `()` for the object
    /// table; `PreparedDirectCommit` for offsets (the commit mode: volatile
    /// log, no graph work, or native graph; the log's plan identity; the
    /// transaction; whether the commit rewrites local handles).
    type Prepared: Send + core::fmt::Debug;
    /// Authority held across an uncertain commit point, from
    /// `acquire_commit_admission` until the commit ends (or, quarantined, until
    /// recovery). `()` for the object table; for offsets
    /// `DirectChainPublicationGuard`: the direct-chain publication gate (held
    /// shared with the gates of the written objects, or exclusively), a user
    /// region permit and, when the commit rewrites local handles, the guard
    /// that freezes Store attachment while references are relocated.
    type Admission: Send + core::fmt::Debug;
    /// Relocation targets of rewritten edges, from `relocation_targets` to
    /// `publish_relocated`: `()` for the object table; for offsets a map from
    /// each object the commit published to its new physical word, built from
    /// the append receipts (`markers`).
    type Targets;
    /// Chain publication plan handed to the stream publisher, from
    /// `prepare_publication_plan` to `publish_object_publications`: `()` for
    /// the object table; `DirectPublicationPlan` for offsets (the batch's
    /// timestamp and each object's predecessor record, which the appended
    /// records link to in their version chains).
    type PublicationPlan: Send;

    /// Classify the commit before any effect; must not mutate durable state.
    /// Called once per commit after promotion and local-object finalization
    /// (`prepare_commit_with_admission`, `vm/libcalls.rs`). Offsets classify
    /// the commit (volatile log, no graph work, or native graph) and, for a
    /// native graph, record each written object's current record as its chain
    /// base and pin its source (RAM state in `DirectStateExt`). An error
    /// fails the commit before any effect.
    fn prepare_commit(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
        objects: &ObjectTable,
    ) -> Result<Self::Prepared>;
    /// Take the commit's admission right after `prepare_commit`, or again on
    /// an MVCC terminal retry that holds none. `Ok(None)` is a commit that
    /// needs no admission (always for the object table; for offsets, every
    /// commit but a native graph). Offsets check the prepared transaction and
    /// log are unchanged, then take the direct-chain publication gate: the
    /// gates of the written objects, in ascending order, under a shared hold,
    /// when the commit only appends to existing chains; the region-wide gate
    /// exclusively otherwise. If the commit rewrites local handles it also
    /// freezes Store attachment until the commit's root fixups finish. Fails
    /// if the gate needs recovery.
    fn acquire_commit_admission(
        prepared: &Self::Prepared,
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        runtime: &TransactionRegionRuntime,
    ) -> Result<Option<Self::Admission>>;
    /// Prove the plan still matches the transaction before publication: at
    /// the start of the single-version certified commit
    /// (`vm/libcalls/single_version_commit.rs`), after certification was
    /// acquired. Offsets fail when the transaction or log changed, when a
    /// no-graph commit gained graph work, or when a commit classified as not
    /// rewriting local handles now would (promotion after classification).
    fn validate_pending_commit(
        prepared: &Self::Prepared,
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        objects: &ObjectTable,
    ) -> Result<()>;
    /// Prove the plan still matches the prepared publications and root delta.
    /// Called once they are staged (single-version and MVCC commits) and again
    /// at the commit point (`publish_transaction_commit_authority`, with an
    /// empty root delta; the MVCC terminal commit, with its retained one).
    /// Offsets fail when a no-graph commit acquired object, global or table
    /// publications or roots, or when a native-graph commit's chain
    /// publication or relocation admission is no longer held.
    fn validate_commit(
        prepared: &Self::Prepared,
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        publications: &[PendingPublication],
        roots: &PersistentRootDelta,
    ) -> Result<()>;
    /// Keep the admission after an uncertain commit point. Called with the
    /// commit's admission once the single-version certified commit returned,
    /// whatever its result. Offsets store it in `DirectStateExt` only when
    /// the publication outcome is uncertain (`publication_requires_recovery`),
    /// so the gate stays closed until recovery; otherwise it is dropped here,
    /// which releases it. The object table drops `None`.
    fn retain_quarantined_admission(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
        admission: Option<Self::Admission>,
    );
    /// Targets the commit point must relocate references to, when it has any;
    /// `None` publishes the commit point without relocation. Called at the
    /// commit point with the batch's publications and append receipts
    /// (`publish_transaction_commit_authority`). Offsets return the
    /// published objects' new words only when the prepared commit rewrites
    /// local handles and the map is non-empty.
    fn relocation_targets(
        prepared: &Self::Prepared,
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        publications: &[PendingPublication],
        markers: &[PendingCommitLogEntry],
    ) -> Result<Option<Self::Targets>>;
    /// Run `publish` (the commit-point publication,
    /// `publish_commit_lp_authority`) with every reference rewritten to
    /// `targets` admitted: offsets check the relocation admission, prepare the
    /// rewrite of every stack, global, table and workspace word that names a
    /// published object, run `publish`, and install the rewrites only after
    /// it succeeded (`publish_direct_reference_relocation_admitted`,
    /// `store/transaction_stack_roots.rs`). The object table never has
    /// targets (`relocation_targets` returns `None`), so its implementation is
    /// unreachable and refuses.
    fn publish_relocated<R>(
        store: &mut StoreOpaque,
        targets: &Self::Targets,
        publish: impl FnOnce(
            &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
            &mut ObjectTable,
        ) -> Result<R>,
    ) -> Result<R>;
    /// Plan the durable chain of a publication batch, if the mode has one,
    /// before the batch is appended to stream `stream_id` for transaction
    /// `txid` (`publish_object_publications_before_commit_with_markers`,
    /// `state.rs`, after the batch's type layouts are ensured). `None` for the
    /// object table, and for offsets on a volatile log. Offsets otherwise
    /// plan the chain links of the batch's objects and, for the first batch
    /// that writes objects, begin the commit's pending direct publication
    /// (a commit record with a reserved timestamp, kept in `DirectStateExt`),
    /// which `after_commit_lp`, `finish_outcome` or `abort_outcome` later
    /// settle.
    fn prepare_publication_plan(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
        objects: &ObjectTable,
        stream_id: u32,
        txid: u32,
        publications: &[PendingPublication],
    ) -> Result<Option<Self::PublicationPlan>>;
    /// Append a publication batch to the bound stream through `sink` (the
    /// stream's [`DurableSink`]) and return one append receipt
    /// ([`PendingCommitLogEntry`]) per publication, in order. Both modes use
    /// the [`StreamPublisher`]; offsets attach the plan from
    /// `prepare_publication_plan` (`with_direct_chain`) so the appended
    /// records carry their chain metadata. The result goes to
    /// `settle_publication` whether it succeeded or not.
    fn publish_object_publications<S: DurableSink>(
        sink: &mut S,
        stream_id: u32,
        txid: u32,
        plan: Option<Self::PublicationPlan>,
        publications: &[PendingPublication],
    ) -> Result<Vec<PendingCommitLogEntry>>;
    /// Install or quarantine according to the outcome of a publication batch,
    /// right after `publish_object_publications`, before the caller sees its
    /// result. Offsets (on a durable log) install the batch's records as
    /// members of the direct-chain registry on success; on an append error,
    /// or if the install fails, they quarantine the active publication for
    /// recovery. An `Err` here is an error of the settlement itself; the
    /// append's own error is returned by the caller. The object table does
    /// nothing.
    fn settle_publication(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
        publications: &[PendingPublication],
        result: &Result<Vec<PendingCommitLogEntry>>,
    ) -> Result<()>;
    /// Take ownership of the decision once the commit point is durable: the
    /// last step of `publish_commit_lp_authority` (`state.rs`). When the
    /// commit owns the decision, offsets commit the pending direct
    /// publication at its reserved timestamp (under MVCC, by publishing its
    /// coordinator registration) and retire it as `finish_outcome` does; a
    /// decision MVCC owns across domains is left untouched here. The object
    /// table does nothing.
    fn after_commit_lp(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
    ) -> Result<()>;
    /// Retire the publication outcome after the transaction ended: called by
    /// `clear_active` (`state.rs`) and the MVCC record cleanup
    /// (`publish_mvcc_record_and_cleanup`). Offsets record a committed
    /// timestamp with the direct-chain registry, drop the chain bases and
    /// source pins, and fail (keeping the outcome) while it is still pending.
    fn finish_outcome(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
    ) -> Result<()>;
    /// Retire the publication outcome of an aborted transaction: called by
    /// the abort paths (`abort`, `abort_allocated_objects`, the conflict-abort
    /// cleanup in `state.rs`; `finish_mvcc_pre_decision_failure`). Offsets
    /// refuse while the publication requires recovery, abort a pending
    /// outcome, forget its births in the direct-chain registry (rule B, so the
    /// objects can be promoted again), then retire it as `finish_outcome`
    /// does.
    fn abort_outcome(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
    ) -> Result<()>;
    /// Retain escaping volatile objects as roots before commit promotion: the
    /// first step of every commit (`preserve_transaction_commit_references`,
    /// after the mutator is suppressed). Offsets walk the transaction stack
    /// roots and preserve every transaction object a non-persistent word
    /// names, rewriting no slot; with no transaction-local object they only
    /// check the walk's preconditions. The object table does nothing.
    fn preserve_commit_stack_roots(store: &mut StoreOpaque) -> Result<()>;
}

/// The commit staging of a mode that stages nothing (`CommitStaging`, and
/// `MvccCommitStaging` in MVCC builds): no plan, admission, relocation or
/// publication plan (every associated type is `()`), and the stream
/// publisher's ordinary publication. It has no relocation targets, so its
/// `publish_relocated` is unreachable and refuses. A type, never a value.
///
/// **Selected by:** `ObjectTableAddressing` names `NoCommitStaging<Self>` as
/// its `Addressing::Commit`, so it is `SelectedCommitStaging` in the default
/// build (no `transaction-address-offset`).
///
/// **Compared with siblings:** `DirectCommitStaging` (offsets) classifies
/// the commit, takes the direct-chain publication gate, plans each batch's
/// version-chain links, relocates local handles at the commit point and
/// settles the outcome in the direct-chain registry. The object table
/// needs none of this: a reference names an identity, which a commit never
/// moves, so every hook here is a no-op apart from the ordinary publication.
///
/// **State:** stateless; field `0` is a `PhantomData<fn() -> A>` that only
/// names the mode `A` (no ownership, `Send` and `Sync` for every `A`).
///
/// **Hot path:** on every default-build (Zero, object table) commit; every
/// hook but `publish_object_publications` (and the unreached
/// `publish_relocated`) is an `#[inline(always)]` no-op, so the commit pays
/// no admission, lock or allocation for addressing.
///
/// Manual: M04 4.5 (Addressing component); M02 2.3 (The commit sequence).
pub(crate) struct NoCommitStaging<A>(PhantomData<fn() -> A>);

impl<A: Addressing> CommitStaging for NoCommitStaging<A> {
    type Addressing = A;
    type Prepared = ();
    type Admission = ();
    type Targets = ();
    type PublicationPlan = ();

    #[inline(always)]
    fn prepare_commit(
        _state: &mut TransactionStateG<A::Components>,
        _objects: &ObjectTable,
    ) -> Result<()> {
        Ok(())
    }
    /// Always `Ok(None)`: no commit needs an admission.
    #[inline(always)]
    fn acquire_commit_admission(
        _prepared: &(),
        _state: &TransactionStateG<A::Components>,
        _runtime: &TransactionRegionRuntime,
    ) -> Result<Option<()>> {
        Ok(None)
    }
    #[inline(always)]
    fn validate_pending_commit(
        _prepared: &(),
        _state: &TransactionStateG<A::Components>,
        _objects: &ObjectTable,
    ) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn validate_commit(
        _prepared: &(),
        _state: &TransactionStateG<A::Components>,
        _publications: &[PendingPublication],
        _roots: &PersistentRootDelta,
    ) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn retain_quarantined_admission(
        _state: &mut TransactionStateG<A::Components>,
        _admission: Option<()>,
    ) {
    }
    /// Always `Ok(None)`: the commit point never relocates, so
    /// `publish_relocated` below is not reached through the commit pipeline.
    #[inline(always)]
    fn relocation_targets(
        _prepared: &(),
        _state: &TransactionStateG<A::Components>,
        _publications: &[PendingPublication],
        _markers: &[PendingCommitLogEntry],
    ) -> Result<Option<()>> {
        Ok(None)
    }
    /// Unreachable: `relocation_targets` always returns `Ok(None)`, and the
    /// commit point calls this only with `Some` targets (`vm/libcalls.rs`).
    /// Refuses (`bail!`) rather than running `publish`.
    #[inline]
    fn publish_relocated<R>(
        _store: &mut StoreOpaque,
        _targets: &(),
        _publish: impl FnOnce(&mut TransactionStateG<A::Components>, &mut ObjectTable) -> Result<R>,
    ) -> Result<R> {
        bail!("a mode without commit staging has no relocation targets")
    }
    #[inline(always)]
    fn prepare_publication_plan(
        _state: &mut TransactionStateG<A::Components>,
        _objects: &ObjectTable,
        _stream_id: u32,
        _txid: u32,
        _publications: &[PendingPublication],
    ) -> Result<Option<()>> {
        Ok(None)
    }
    /// The plain `StreamPublisher` publication, with no chain plan.
    #[inline]
    fn publish_object_publications<S: DurableSink>(
        sink: &mut S,
        stream_id: u32,
        txid: u32,
        _plan: Option<()>,
        publications: &[PendingPublication],
    ) -> Result<Vec<PendingCommitLogEntry>> {
        StreamPublisher::new(sink, stream_id, txid)
            .publish_object_publications_before_commit_with_markers(publications)
    }
    #[inline(always)]
    fn settle_publication(
        _state: &mut TransactionStateG<A::Components>,
        _publications: &[PendingPublication],
        _result: &Result<Vec<PendingCommitLogEntry>>,
    ) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn after_commit_lp(_state: &mut TransactionStateG<A::Components>) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn finish_outcome(_state: &mut TransactionStateG<A::Components>) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn abort_outcome(_state: &mut TransactionStateG<A::Components>) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn preserve_commit_stack_roots(_store: &mut StoreOpaque) -> Result<()> {
        Ok(())
    }
}
