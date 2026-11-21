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
    /// names this type back.
    type Addressing: Addressing;
    /// What `prepare_commit` decided; carried across commit retries.
    type Prepared: Send + core::fmt::Debug;
    /// Authority held across an uncertain commit point.
    type Admission: Send + core::fmt::Debug;
    /// Relocation targets of rewritten edges.
    type Targets;
    /// Chain publication plan handed to the stream publisher.
    type PublicationPlan: Send;

    /// Classify the commit before any effect; must not mutate durable state.
    fn prepare_commit(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
        objects: &ObjectTable,
    ) -> Result<Self::Prepared>;
    /// Freeze Store attachment until the commit's root fixups finish.
    fn acquire_commit_admission(
        prepared: &Self::Prepared,
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        runtime: &TransactionRegionRuntime,
    ) -> Result<Option<Self::Admission>>;
    /// Prove the plan still matches the transaction before publication.
    fn validate_pending_commit(
        prepared: &Self::Prepared,
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        objects: &ObjectTable,
    ) -> Result<()>;
    /// Prove the plan still matches the prepared publications.
    fn validate_commit(
        prepared: &Self::Prepared,
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        publications: &[PendingPublication],
        roots: &PersistentRootDelta,
    ) -> Result<()>;
    /// Keep the admission after an uncertain commit point.
    fn retain_quarantined_admission(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
        admission: Option<Self::Admission>,
    );
    /// Targets the commit point must relocate references to, when it has any.
    fn relocation_targets(
        prepared: &Self::Prepared,
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        publications: &[PendingPublication],
        markers: &[PendingCommitLogEntry],
    ) -> Result<Option<Self::Targets>>;
    /// Run `publish` with every reference rewritten to `targets` admitted.
    fn publish_relocated<R>(
        store: &mut StoreOpaque,
        targets: &Self::Targets,
        publish: impl FnOnce(
            &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
            &mut ObjectTable,
        ) -> Result<R>,
    ) -> Result<R>;
    /// Plan the durable chain of a publication batch, if the mode has one.
    fn prepare_publication_plan(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
        objects: &ObjectTable,
        stream_id: u32,
        txid: u32,
        publications: &[PendingPublication],
    ) -> Result<Option<Self::PublicationPlan>>;
    /// Append a publication batch to the bound stream.
    fn publish_object_publications<S: DurableSink>(
        sink: &mut S,
        stream_id: u32,
        txid: u32,
        plan: Option<Self::PublicationPlan>,
        publications: &[PendingPublication],
    ) -> Result<Vec<PendingCommitLogEntry>>;
    /// Install or quarantine according to the outcome of a publication batch.
    fn settle_publication(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
        publications: &[PendingPublication],
        result: &Result<Vec<PendingCommitLogEntry>>,
    ) -> Result<()>;
    /// Take ownership of the decision once the commit point is durable.
    fn after_commit_lp(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
    ) -> Result<()>;
    /// Retire the publication outcome after the transaction ended.
    fn finish_outcome(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
    ) -> Result<()>;
    /// Retire the publication outcome of an aborted transaction.
    fn abort_outcome(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
    ) -> Result<()>;
    /// Retain escaping volatile objects as roots before commit promotion.
    fn preserve_commit_stack_roots(store: &mut StoreOpaque) -> Result<()>;
}

/// The commit staging of a mode that stages nothing (the object table): no
/// plan, admission, relocation or publication plan (every associated type is
/// `()`), the stream publisher's ordinary publication, and `publish_relocated`
/// runs the publication on the Store's state of mode `A`. A type, never a
/// value.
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
    #[inline(always)]
    fn relocation_targets(
        _prepared: &(),
        _state: &TransactionStateG<A::Components>,
        _publications: &[PendingPublication],
        _markers: &[PendingCommitLogEntry],
    ) -> Result<Option<()>> {
        Ok(None)
    }
    #[inline]
    fn publish_relocated<R>(
        store: &mut StoreOpaque,
        _targets: &(),
        publish: impl FnOnce(&mut TransactionStateG<A::Components>, &mut ObjectTable) -> Result<R>,
    ) -> Result<R> {
        let (state, objects) = store
            .transaction_state_for_mode_and_object_table_mut::<A>()
            .context("object-table addressing is not this build's addressing mode")?;
        publish(state, objects)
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
