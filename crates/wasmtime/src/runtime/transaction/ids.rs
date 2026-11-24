use core::cell::Cell;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct TransactionId(pub(crate) u64);

std::thread_local! {
    static CURRENT_TRANSACTION: Cell<Option<TransactionId>> = const { Cell::new(None) };
}

pub(super) fn current_thread_transaction() -> Option<TransactionId> {
    CURRENT_TRANSACTION.with(Cell::get)
}

pub(super) fn replace_current_thread_transaction(
    transaction: Option<TransactionId>,
) -> Option<TransactionId> {
    CURRENT_TRANSACTION.with(|current| {
        let previous = current.get();
        current.set(transaction);
        previous
    })
}

#[cfg(test)]
pub(super) fn current_thread_transaction_for_test() -> Option<TransactionId> {
    current_thread_transaction()
}

#[cfg(test)]
pub(super) fn clear_current_thread_transaction_for_test() {
    replace_current_thread_transaction(None);
}

#[cfg(test)]
pub(super) struct ClearCurrentThreadTransactionOnDrop;

#[cfg(test)]
impl Drop for ClearCurrentThreadTransactionOnDrop {
    fn drop(&mut self) {
        clear_current_thread_transaction_for_test();
    }
}

#[cfg(test)]
pub(super) fn clear_current_thread_transaction_on_drop_for_test()
-> ClearCurrentThreadTransactionOnDrop {
    ClearCurrentThreadTransactionOnDrop
}

impl TransactionId {
    pub(crate) fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    pub(crate) fn as_raw(self) -> u64 {
        self.0
    }
}

/// The identity of a transactional object: the index of its slot in the
/// Store's `ObjectTable`, carried in every durable data record of the object
/// (`object_id` of the record header). Implements `HomeKey` (in
/// `home_versions.rs`) as the identity key, with `IDENTITY` true.
///
/// **Selected by:** as the home key, object-table addressing
/// (`ObjectTableAddressing`'s `HomeAddressing::Key`, the default, without
/// `transaction-address-offset`). The identity itself exists in every build.
///
/// **Compared with siblings:** `DirectHomeKey` (persistent offsets) names a
/// home by its record offset and needs the store's identity index; an
/// `ObjectId` key needs no index (`from_identity` is `Some`), validates a
/// home read by its own shard's generation, and lets a home move (the slot is
/// repointed) while its chain keeps its key.
///
/// **State:** one `u64` index; `Copy`, ordered and hashed by it.
///
/// **Hot path:** as a key, `shard` is `object_index % 64` and every other
/// `HomeKey` member is the identity, all `#[inline(always)]`. Not on the Zero
/// path as a key (Zero keeps no store).
///
/// Manual: M06 6.2 (The data structure, "Keys").
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct ObjectId {
    /// The object's slot index in the `ObjectTable` (`slots[object_index]`).
    /// A volatile object reuses a freed slot or takes the next one; with a
    /// shared region runtime, a persistent or workspace-shared object takes
    /// the region's next persistent index
    /// (`allocate_persistent_object_id_at_least`), unique across the Stores
    /// sharing the region.
    pub(crate) object_index: u64,
}
