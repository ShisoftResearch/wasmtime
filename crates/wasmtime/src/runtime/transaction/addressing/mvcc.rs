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
/// # Implementing
///
/// `NoCommitStaging` has the impl below for every mode; a mode with its own
/// commit staging implements it for that type in this file (offsets:
/// `DirectCommitStaging`). Required through the `Addressing::Commit` bound
/// (`VisibilityCommitStaging`) in MVCC builds.
pub(crate) trait MvccCommitStaging: CommitStaging {
    /// The commit publishes a physical graph (a resumed partial batch cannot).
    fn publishes_native_graph(prepared: &Self::Prepared) -> bool;
    /// Destinations of an accepted publication.
    fn committed_targets(
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        publications: &[PendingPublication],
        markers: &[PendingCommitLogEntry],
    ) -> Result<Self::Targets>;
    /// Point a committed table granule's elements at their destinations.
    fn rewrite_committed_table_value(
        targets: &Self::Targets,
        value: TableGranuleSnapshot,
    ) -> Result<TableGranuleSnapshot>;
    /// A quarantined commit point owner may keep driving its terminal commit.
    fn quarantined_owner(
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        thread_transaction: Option<TransactionId>,
        stream_id: u32,
        txid: u32,
    ) -> bool;
    /// Stage the native chain publication of a durable MVCC commit and keep
    /// RAM history only for objects the physical chain does not hold.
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
/// # Implementing
///
/// Implement it for the mode in this file; a mode without explicit bindings
/// bails, as the object table does. Required of every mode in MVCC builds
/// through [`CompleteAddressing`](super::CompleteAddressing)
/// (`VisibilityAddressing`).
pub(crate) trait MvccExternAddressing: ExternAddressing {
    /// The durable identity bound to a native extern slot.
    fn extern_durable_identity_for_native(
        store: &mut StoreOpaque,
        raw: u32,
    ) -> Result<DurableExternIdentity>;
    /// The native extern slot of an explicitly bound durable identity.
    fn extern_native_for_durable_identity(
        store: &mut StoreOpaque,
        identity: DurableExternIdentity,
    ) -> Result<u32>;
}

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
    fn extern_durable_identity_for_native(
        _store: &mut StoreOpaque,
        _raw: u32,
    ) -> Result<DurableExternIdentity> {
        bail!("object-table references have no explicit durable extern bindings")
    }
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
        fn extern_durable_identity_for_native(
            store: &mut StoreOpaque,
            raw: u32,
        ) -> Result<DurableExternIdentity> {
            store.direct_extern_durable_identity_for_native(raw)
        }
        fn extern_native_for_durable_identity(
            store: &mut StoreOpaque,
            identity: DurableExternIdentity,
        ) -> Result<u32> {
            store.direct_extern_native_for_durable_identity(identity)
        }
    }
}
