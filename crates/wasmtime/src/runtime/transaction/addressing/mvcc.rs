//! The MVCC-only hooks of an addressing mode. Compiled only with
//! `transaction-mvcc`, as traits beside `Addressing`, so the shape of the
//! addressing interface does not depend on the visibility feature.

use super::{Addressing, CommitStaging, ExternAddressing, NoCommitStaging, ObjectTableAddressing};
use crate::prelude::*;
use crate::runtime::store::StoreOpaque;
use crate::runtime::transaction::TableGranuleSnapshot;
use crate::runtime::transaction::TransactionId;
use crate::runtime::transaction::durable_ref::DurableExternIdentity;
use crate::runtime::transaction::mvcc::{
    CommitRecord, PendingCommitRegistration, PreparedDomainValues,
};
use crate::runtime::transaction::persist::{PendingCommitLogEntry, PendingPublication};
use crate::runtime::transaction::state::TransactionStateG;
use alloc::sync::Arc;

/// The commit-staging hooks a mode needs only under MVCC, on its
/// `Addressing::Commit`: the commit's native graph and its committed targets,
/// the quarantined owner's terminal-commit retry, and the native chain
/// history of an MVCC commit.
///
/// Implemented by `NoCommitStaging<A>` (object table: every hook is the
/// identity or a no-op) and, under `transaction-address-offset`,
/// `DirectCommitStaging`; the build's is `SelectedCommitStaging`
/// (`<SelectedAddressing as Addressing>::Commit`). Called only by the MVCC
/// terminal commit (`vm/libcalls/mvcc_commit.rs`) and the retention of an
/// uncertain terminal commit (`TransactionState::install_mvcc_terminal_commit`,
/// `state/mvcc_commit.rs`); single-version builds see the empty
/// `VisibilityCommitStaging` instead (M04 4.5, M02 2.3.6). The `Prepared`
/// and `Targets` types are the ones `CommitStaging` names.
///
/// # Implementing
///
/// `NoCommitStaging` has the impl below for every mode; a mode with its own
/// commit staging implements it for that type in this file (offsets:
/// `DirectCommitStaging`). Required through the `Addressing::Commit` bound
/// (`VisibilityCommitStaging`) in MVCC builds.
pub(crate) trait MvccCommitStaging: CommitStaging {
    /// The commit publishes a physical graph: its object records are
    /// published as one closed batch, so a resumed commit with a partial
    /// batch is an error rather than a resumption. Read by the MVCC durable
    /// publication step (`publish_mvcc_durable_values`) to choose between the
    /// one-batch path and accepted-prefix progress. `NoCommitStaging`: false;
    /// offsets: the prepared commit's mode is `NativeGraph`.
    fn publishes_native_graph(prepared: &Self::Prepared) -> bool;
    /// Destinations of an accepted publication: for each published object,
    /// where its committed record now lives, built from the append receipts
    /// (`markers`, one per publication). Called once the commit is decided
    /// (`force_complete_mvcc_commit`, after the commit point or a markerless
    /// irreversible decision), before the table granules are installed.
    /// `NoCommitStaging`: `()`; offsets: the map from object to the reference
    /// word of its new record, offset and block generation
    /// (`direct_publication_targets`). An error fails the install after the
    /// commit point.
    fn committed_targets(
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        publications: &[PendingPublication],
        markers: &[PendingCommitLogEntry],
    ) -> Result<Self::Targets>;
    /// Point a committed table granule's elements at their destinations
    /// (`targets` from `committed_targets`), before the granule is installed:
    /// newly grown granules were not in the pre-commit root inventory, so
    /// their identities must use this publication's records. `NoCommitStaging`
    /// returns `value` unchanged; offsets turn each `PersistentObjectRef`
    /// with a target into a `TxnRef` of its record.
    fn rewrite_committed_table_value(
        targets: &Self::Targets,
        value: TableGranuleSnapshot,
    ) -> Result<TableGranuleSnapshot>;
    /// A quarantined commit point owner may keep driving its terminal commit:
    /// true when no transaction is bound to this thread (quarantine clears
    /// it), the Store requires recovery, and its active publication is in
    /// the recovery-required phase for this transaction, `stream_id` and
    /// `txid`. Called by `TransactionState::install_mvcc_terminal_commit`,
    /// which otherwise requires the thread's own active transaction.
    /// `NoCommitStaging`: false; offsets: `quarantined_direct_owner`.
    fn quarantined_owner(
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        thread_transaction: Option<TransactionId>,
        stream_id: u32,
        txid: u32,
    ) -> bool;
    /// Stage the native chain publication of a durable MVCC commit and keep
    /// RAM history only for objects the physical chain does not hold. Called
    /// once at prepare, before the MVCC domains receive the prepared values
    /// (`begin_prepare`). Offsets, with native direct storage: when the
    /// commit publishes an object, reserve its timestamp and register the
    /// chain publication, then drop every durably published object from
    /// `physical_values` (its versions live in the chain). `NoCommitStaging`:
    /// nothing. An error aborts the commit before its commit point.
    fn stage_native_commit_history(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
        pending: &mut PendingCommitRegistration,
        stream_id: u32,
        txid: u32,
        commit: &Arc<CommitRecord>,
        durable_publications: &[PendingPublication],
        physical_values: &mut PreparedDomainValues,
    ) -> Result<()>;
}

/// The Store's explicit durable extern bindings, which only MVCC builds keep
/// (their Store functions are compiled with `transaction-mvcc`,
/// `store/direct_extern_roots.rs`): the durable identity of a native extern
/// slot and the reverse.
///
/// Implemented by `ObjectTableAddressing` (both hooks bail) and, under
/// `transaction-address-offset`, `PersistentOffset` (delegating to the
/// Store's `direct_extern_*` functions); called as `SelectedAddressing::...`
/// by the MVCC commit and the transactional global and table snapshots
/// (`vm/libcalls/mvcc_commit.rs`, `vm/libcalls.rs`), which turn a native
/// extern word into a durable identity for a value the shared MVCC
/// visibility holds, and back. Contract: both directions require an
/// explicit Store-owned durable binding of the extern; an unbound one is an
/// error, never a fresh binding.
///
/// # Implementing
///
/// Implement it for the mode in this file; a mode without explicit bindings
/// bails, as the object table does. Required of every mode in MVCC builds
/// through [`CompleteAddressing`](super::CompleteAddressing)
/// (`VisibilityAddressing`).
pub(crate) trait MvccExternAddressing: ExternAddressing {
    /// The durable identity bound to a native extern slot `raw`. Called when
    /// an MVCC snapshot of a global or table element names a native extern
    /// (`semantic_transaction_global_snapshot`,
    /// `semantic_transaction_table_granule`, `vm/libcalls/mvcc_commit.rs`).
    /// Offsets refresh the Store's bindings and fail unless the identity has
    /// an explicit binding; the object table always fails.
    fn extern_durable_identity_for_native(
        store: &mut StoreOpaque,
        raw: u32,
    ) -> Result<DurableExternIdentity>;
    /// The native extern slot of an explicitly bound durable identity: the
    /// inverse of `extern_durable_identity_for_native`. Called when a
    /// snapshot value is validated or materialized back into this Store
    /// (`validate_extern_root_capability`,
    /// `materialize_transaction_global_snapshot`,
    /// `materialize_transaction_table_snapshot`, `vm/libcalls.rs`). Fails
    /// when the identity has no explicit binding or is not registered in this
    /// Store; the object table always fails.
    fn extern_native_for_durable_identity(
        store: &mut StoreOpaque,
        identity: DurableExternIdentity,
    ) -> Result<u32>;
}

/// The object table's MVCC commit hooks (any mode `A` whose commit staging is
/// `NoCommitStaging<A>`): no native graph, `()` targets, table granules
/// unchanged, never a quarantined owner, no chain history to stage. Compiled
/// in every MVCC build.
impl<A: Addressing> MvccCommitStaging for NoCommitStaging<A> {
    #[inline(always)]
    fn publishes_native_graph(_prepared: &()) -> bool {
        false
    }
    #[inline(always)]
    fn committed_targets(
        _state: &TransactionStateG<A::Components>,
        _publications: &[PendingPublication],
        _markers: &[PendingCommitLogEntry],
    ) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn rewrite_committed_table_value(
        _targets: &(),
        value: TableGranuleSnapshot,
    ) -> Result<TableGranuleSnapshot> {
        Ok(value)
    }
    #[inline(always)]
    fn quarantined_owner(
        _state: &TransactionStateG<A::Components>,
        _thread_transaction: Option<TransactionId>,
        _stream_id: u32,
        _txid: u32,
    ) -> bool {
        false
    }
    #[inline(always)]
    fn stage_native_commit_history(
        _state: &mut TransactionStateG<A::Components>,
        _pending: &mut PendingCommitRegistration,
        _stream_id: u32,
        _txid: u32,
        _commit: &Arc<CommitRecord>,
        _durable_publications: &[PendingPublication],
        _physical_values: &mut PreparedDomainValues,
    ) -> Result<()> {
        Ok(())
    }
}

impl MvccExternAddressing for ObjectTableAddressing {
    /// Always fails: the object table keeps no explicit durable extern
    /// bindings.
    fn extern_durable_identity_for_native(
        _store: &mut StoreOpaque,
        _raw: u32,
    ) -> Result<DurableExternIdentity> {
        bail!("object-table references have no explicit durable extern bindings")
    }
    /// Always fails, like `extern_durable_identity_for_native`.
    fn extern_native_for_durable_identity(
        _store: &mut StoreOpaque,
        _identity: DurableExternIdentity,
    ) -> Result<u32> {
        bail!("object-table references have no explicit durable extern bindings")
    }
}

// The offsets' MVCC hooks, compiled only where offsets are.
#[cfg(feature = "transaction-address-offset")]
mod offset_hooks {
    use super::super::PersistentOffset;
    use super::super::offset::DirectCommitStaging;
    use super::*;

    impl MvccCommitStaging for DirectCommitStaging {
        #[inline]
        fn publishes_native_graph(prepared: &Self::Prepared) -> bool {
            prepared.publishes_native_graph()
        }
        #[inline]
        fn committed_targets(
            state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
            publications: &[PendingPublication],
            markers: &[PendingCommitLogEntry],
        ) -> Result<Self::Targets> {
            state.direct_publication_targets(publications, markers)
        }
        /// Rebuilds the granule: each `PersistentObjectRef` with a target
        /// becomes a `TxnRef` holding the reference word of its new record;
        /// every other element is kept.
        fn rewrite_committed_table_value(
            targets: &Self::Targets,
            value: TableGranuleSnapshot,
        ) -> Result<TableGranuleSnapshot> {
            use crate::runtime::transaction::TableElementSnapshot;
            TableGranuleSnapshot::new(
                value
                    .into_elements()
                    .into_iter()
                    .map(|element| match element {
                        TableElementSnapshot::PersistentObjectRef(object) => targets
                            .get(&object)
                            .copied()
                            .map(TableElementSnapshot::TxnRef)
                            .unwrap_or(element),
                        other => other,
                    })
                    .collect(),
            )
        }
        #[inline]
        fn quarantined_owner(
            state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
            thread_transaction: Option<TransactionId>,
            stream_id: u32,
            txid: u32,
        ) -> bool {
            state.quarantined_direct_owner(thread_transaction, stream_id, txid)
        }
        /// Does nothing without native direct storage. Otherwise reserves a
        /// timestamp and registers the chain publication only when an object
        /// is published, and always drops every durably published object
        /// from `physical_values` (one `BTreeSet` built per commit).
        fn stage_native_commit_history(
            state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
            pending: &mut PendingCommitRegistration,
            stream_id: u32,
            txid: u32,
            commit: &Arc<CommitRecord>,
            durable_publications: &[PendingPublication],
            physical_values: &mut PreparedDomainValues,
        ) -> Result<()> {
            if !state.has_native_direct_storage() {
                return Ok(());
            }
            if durable_publications
                .iter()
                .any(crate::runtime::transaction::persist::direct_graph::is_object)
            {
                let timestamp = pending.reserve_timestamp()?;
                state.set_direct_chain_publication(stream_id, txid, timestamp, commit.clone())?;
            }
            // Durable object versions live in the physical chain. Keep RAM history
            // only for volatile objects and the other MVCC domains.
            let persisted = durable_publications
                .iter()
                .filter_map(|publication| {
                    crate::runtime::vm::unpack_object_granule_id(publication.logical_id).ok()
                })
                .map(|(_, object_index)| crate::runtime::transaction::ObjectId { object_index })
                .collect::<alloc::collections::BTreeSet<_>>();
            physical_values
                .objects
                .retain(|object, _| !persisted.contains(object));
            Ok(())
        }
    }

    impl MvccExternAddressing for PersistentOffset {
        /// Refreshes the bindings, finds or registers the extern's live
        /// identity in the durable registry, then fails unless the Store holds
        /// an explicit binding for it.
        fn extern_durable_identity_for_native(
            store: &mut StoreOpaque,
            raw: u32,
        ) -> Result<DurableExternIdentity> {
            store.direct_extern_durable_identity_for_native(raw)
        }
        /// Refreshes the bindings and fails unless `identity` has an explicit
        /// binding and is registered in this Store.
        fn extern_native_for_durable_identity(
            store: &mut StoreOpaque,
            identity: DurableExternIdentity,
        ) -> Result<u32> {
            store.direct_extern_native_for_durable_identity(identity)
        }
    }
}
