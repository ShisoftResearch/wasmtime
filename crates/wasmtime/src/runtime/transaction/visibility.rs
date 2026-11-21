use super::object_value::{ObjectRead, ObjectReadResult};
use super::{GlobalSnapshot, GranuleId, ObjectId, ObjectPayload, TableGranuleSnapshot};
use super::gc_step::GcVisibilityNeed;
use super::home_versions::{SelectedHomeStore, SnapshotPinSource};
use crate::prelude::*;
use alloc::sync::Arc;

// Unit tests also compile the single-version policy to exercise its typed reads
// when MVCC is selected; normal MVCC libraries compile only the MVCC policy.
#[cfg(any(not(feature = "transaction-mvcc"), test))]
mod single_version;

#[cfg(feature = "transaction-mvcc")]
use super::mvcc::visibility as mvcc;

// The public enum mirrors `MULTIVERSION`; the selected type agrees.
const _: () = assert!(
    <SelectedVisibility as Visibility>::MULTIVERSION
        == <SelectedVisibility as Visibility>::KIND.multiversion()
);
// `READ_WITNESSES` replaced the single-version gates of the lock authority.
const _: () = assert!(
    <SelectedVisibility as Visibility>::READ_WITNESSES == !cfg!(feature = "transaction-mvcc")
);

// Variant-only state is zero-sized where the variant is not selected: a
// single-version build keeps no visibility state and no read back-off outside
// the read witnesses.
const _: () = assert!(
    <SelectedVisibility as Visibility>::MULTIVERSION
        || core::mem::size_of::<
            <SelectedVisibility as Visibility>::State<super::SelectedAddressing>,
        >() == 0
);
const _: () = assert!(
    <SelectedVisibility as Visibility>::READ_WITNESSES
        == (core::mem::size_of::<<SelectedVisibility as Visibility>::ReadBackoff>() != 0)
);

/// What only one visibility keeps in the transaction state
/// (`Visibility::State`): a per-variant struct, zero-sized for a visibility
/// that keeps nothing (`SingleVersionState`). The active transaction's lives
/// in the state; a suspended transaction's moves into its workspace.
pub(crate) trait VisibilityState: Default + core::fmt::Debug {
    /// A terminal commit that outlives the call that began it is in flight;
    /// the unwind boundary keeps its workspace. Only an MVCC commit does.
    fn terminal_commit_pending(&self) -> bool;
    /// Refuse a transaction operation while a terminal commit retry is
    /// pending (`TransactionState::ensure_active`).
    fn ensure_no_terminal_commit(&self) -> Result<()>;
    /// The part a suspended workspace takes with it; Store-level parts stay.
    fn take_workspace(&mut self) -> Self;
    /// Install the part a resumed workspace carried.
    fn install_workspace(&mut self, workspace: Self);
}

/// The flag a failed read witness sets on the object table's mutator
/// (`Visibility::READ_WITNESSES`): while set, the record cache is not used
/// until the workspace is reset. `bool` where reads carry witnesses, the
/// zero-sized `NoReadBackoff` (`mvcc/visibility.rs`) where they never do.
pub(crate) trait ReadBackoff: Copy + Default + core::fmt::Debug + Send {
    /// The cache backed off.
    fn is_set(self) -> bool;
    /// Back off.
    fn set(&mut self);
}

impl ReadBackoff for bool {
    #[inline(always)]
    fn is_set(self) -> bool {
        self
    }
    #[inline(always)]
    fn set(&mut self) {
        *self = true;
    }
}

/// Compile-selected transaction visibility policy.
pub(crate) trait Visibility: Clone + core::fmt::Debug + Default {
    /// The visibility mode this type stands for.
    const KIND: super::TransactionVisibilityMode;
    /// Reads resolve through a per-transaction snapshot of retained versions.
    const MULTIVERSION: bool = matches!(Self::KIND, super::TransactionVisibilityMode::Mvcc);
    /// A read outside the granule lock carries an epoch witness of the
    /// shard it read under, which the lock authority revalidates (the
    /// table mutator's borrowed reads). Single-version only: an MVCC read is
    /// served by its snapshot and needs none.
    const READ_WITNESSES: bool = !Self::MULTIVERSION;
    type Snapshot: core::fmt::Debug;
    /// What only this visibility keeps for a transaction, in the state and
    /// in each suspended workspace. MVCC keeps the terminal commit that
    /// outlives the call that began it (`MvccState`); single-version keeps
    /// nothing (`SingleVersionState`, zero-sized), so the field costs nothing
    /// there.
    type State<A: super::Addressing>: VisibilityState;
    /// The object table mutator's read back-off (`READ_WITNESSES`): `bool`
    /// for single-version reads, zero-sized under MVCC.
    type ReadBackoff: ReadBackoff;

    fn begin_snapshot(&self) -> Result<Self::Snapshot>;
    fn snapshot_timestamp(snapshot: &Self::Snapshot) -> CommitTimestamp;
    fn finish_snapshot(&self, snapshot: Self::Snapshot) -> Result<()>;

    fn read_memory<F>(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: F,
    ) -> Result<Vec<u8>>
    where
        F: FnOnce() -> Result<Vec<u8>>;

    fn read_memory_size<F>(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: F,
    ) -> Result<u64>
    where
        F: FnOnce() -> Result<u64>;

    fn read_global<F>(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: F,
    ) -> Result<GlobalSnapshot>
    where
        F: FnOnce() -> Result<GlobalSnapshot>;

    fn read_table<F>(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: F,
    ) -> Result<TableGranuleSnapshot>
    where
        F: FnOnce() -> Result<TableGranuleSnapshot>;

    fn read_table_size<F>(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: F,
    ) -> Result<u64>
    where
        F: FnOnce() -> Result<u64>;

    fn read_object<F>(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        current: F,
    ) -> Result<Option<ObjectPayload>>
    where
        F: FnOnce() -> Result<Option<ObjectPayload>>;

    fn read_object_request<F>(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        request: ObjectRead,
        current: F,
    ) -> Result<Option<ObjectReadResult>>
    where
        F: FnOnce() -> Result<Option<ObjectReadResult>>;

    /// A snapshot read of an object whose versions are its home record and
    /// the region's home version store only (in-place homes on persistent
    /// offsets: the RAM history holds no version of a persistent payload).
    /// The store's version at `snapshot`, decoded by `image` (the caller's
    /// encoding of a home); else the home, read by `current`; `None` when the
    /// store's chain has no version at `snapshot`. Taken under the lock
    /// in-place registration takes, so a commit's pre-image is registered
    /// before or after the whole read. The caller has checked that the home
    /// record was born at or before `snapshot`. Single-version: `current`.
    fn read_home_version<T>(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        image: impl FnOnce(&[u8]) -> Result<T>,
        current: impl FnOnce() -> Result<T>,
    ) -> Result<Option<T>> {
        let _ = (snapshot, object, image);
        current().map(Some)
    }

    /// The RAM history's version of `object` at `snapshot`, never the home
    /// version store's: under in-place homes on offsets it holds only the
    /// volatile period before the object's first promotion, which a snapshot
    /// older than the home record reads. Single-version: none.
    fn read_object_history(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        request: ObjectRead,
    ) -> Result<Option<ObjectReadResult>> {
        let _ = (snapshot, object, request);
        Ok(None)
    }

    // ---- The region's in-place home version store (`version_store.rs`) ----
    //
    // The region runtime calls these only where the build's derived facts
    // say the store and this visibility meet (`SNAPSHOT_PINS_VERSION_STORE`),
    // so the defaults are the single-version answers.

    /// The store's snapshot pin: no snapshot reads below it. `None`: no
    /// snapshot ever reads the store.
    fn home_version_snapshot_pin(&self) -> Option<Arc<dyn SnapshotPinSource>> {
        None
    }

    /// Let snapshot reads, certification and the full rebase see the store's
    /// versions. Once per runtime.
    fn attach_home_version_store(&self, store: Arc<SelectedHomeStore>) -> Result<()> {
        let _ = store;
        Ok(())
    }

    /// After a drain: drop the store's chains that collapsed to their
    /// committed `InHome` entry and that no reader can need again. Without
    /// snapshots nothing reads a collapsed chain, so every one goes; MVCC
    /// keeps those certification or the domains still need. Returns how many
    /// were released.
    fn release_collapsed_home_chains(&self, store: &SelectedHomeStore) -> usize {
        store.release_collapsed_chains()
    }

    // ---- Persistent GC admission (`gc_step.rs`, step 7) ----
    //
    // Single-version visibility admits every GC call with its full barrier
    // (there are no snapshots), so a call never asks these; the defaults
    // are the answers of that barrier.

    /// The stamp of the state a GC cycle's E cut captures: no snapshot at or
    /// after it can reach an object that is garbage at E.
    fn gc_cut_timestamp(&self) -> Result<CommitTimestamp> {
        Ok(BASELINE_TIMESTAMP)
    }

    /// Whether `need` holds now, for a step of a call under a trace
    /// admission.
    fn gc_need_met(&self, need: GcVisibilityNeed) -> Result<bool> {
        let _ = need;
        Ok(true)
    }

    /// Whether the full GC barrier could be taken now: no snapshot is open
    /// and no commit is pending. A step that needs it
    /// ([`GcStep::Quiescent`](super::gc_step::GcStep), such as the offset
    /// moving epoch over in-place homes) defers instead of failing while it
    /// cannot be taken.
    fn gc_barrier_available(&self) -> Result<bool> {
        Ok(true)
    }

    /// A reclaiming GC step collected `object`: drop whatever history the
    /// visibility still keeps for it.
    fn forget_collected_object(&self, object: ObjectId) -> Result<()> {
        let _ = object;
        Ok(())
    }

    /// Count the slices a GC call ran under a trace admission.
    fn note_gc_trace_slices(&self, slices: u64) {
        let _ = slices;
    }
}

/// A timestamp assigned to an MVCC commit.
pub(crate) type CommitTimestamp = u64;

/// The immutable timestamp assigned to versions that predate MVCC commits.
pub(crate) const BASELINE_TIMESTAMP: CommitTimestamp = 0;

#[cfg(not(feature = "transaction-mvcc"))]
pub(crate) type SelectedVisibility = single_version::SingleVersionVisibility;

#[cfg(feature = "transaction-mvcc")]
pub(crate) type SelectedVisibility = mvcc::MvccVisibility;

pub(crate) type SelectedVisibilitySnapshot =
    <SelectedVisibility as Visibility>::Snapshot;

/// The visibility state of a transaction state built from bundle `K`.
pub(crate) type VisibilityStateOf<K> = <<K as super::TransactionComponents>::Visibility as Visibility>::State<
    <K as super::TransactionComponents>::Addressing,
>;

/// The read back-off of a transaction state built from bundle `K`.
pub(crate) type ReadBackoffOf<K> =
    <<K as super::TransactionComponents>::Visibility as Visibility>::ReadBackoff;

/// Cloneable facade and copied timestamp for reads in the active workspace.
#[derive(Clone, Debug)]
pub(crate) struct VisibilityReadContext {
    pub(crate) visibility: SelectedVisibility,
    pub(crate) snapshot: CommitTimestamp,
}

#[cfg(test)]
mod tests {
    use super::single_version::SingleVersionVisibility;
    use super::*;
    use crate::runtime::transaction::{
        GlobalSnapshot, GranuleId, ObjectId, ObjectPayload, ObjectValue, TableElementSnapshot,
        TableGranuleSnapshot,
    };

    #[test]
    fn single_version_visibility_passes_all_typed_reads_to_current_state() {
        let visibility = SingleVersionVisibility;
        let granule = GranuleId::TGlobal {
            volatile_owner: None,
            instance: None,
            global_index: 0,
        };
        let table = TableGranuleSnapshot::new(vec![TableElementSnapshot::FuncRef(4)]).unwrap();
        let object = ObjectPayload::Struct(vec![ObjectValue::I32(5)]);

        assert_eq!(
            visibility.read_memory(99, granule, || Ok(vec![1])).unwrap(),
            vec![1]
        );
        assert_eq!(
            visibility.read_memory_size(99, granule, || Ok(2)).unwrap(),
            2
        );
        assert_eq!(
            visibility
                .read_global(99, granule, || Ok(GlobalSnapshot::I32(3)))
                .unwrap(),
            GlobalSnapshot::I32(3)
        );
        assert_eq!(
            visibility
                .read_table(99, granule, || Ok(table.clone()))
                .unwrap(),
            table
        );
        assert_eq!(
            visibility.read_table_size(99, granule, || Ok(4)).unwrap(),
            4
        );
        assert_eq!(
            visibility
                .read_object(99, ObjectId { object_index: 6 }, || Ok(Some(
                    object.clone()
                )))
                .unwrap(),
            Some(object)
        );
    }
}
