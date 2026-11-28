//! Validated scan recovery replaces the live RAM baseline as one guarded swap.
//! Physical object history and retained-E inventories remain native authority;
//! none of the pre-recovery application version tables remain live histories.

use super::{DomainShardGuard, MvccDomainState, MvccRuntime};
use crate::prelude::*;
use crate::runtime::transaction::mvcc::coordinator::PreparedRecoveredCoordinatorInstall;
use crate::runtime::transaction::visibility::CommitTimestamp;

#[derive(Debug)]
pub(crate) struct PreparedRecoveredMvccInstall<'a> {
    coordinator: PreparedRecoveredCoordinatorInstall<'a>,
    /// Every domains shard, ascending.
    domains: Vec<DomainShardGuard<'a>>,
}

/// Keep this value until every outer recovery lock has been released: payload
/// buffers, commit Arcs and native extern history must be dropped outside locks.
#[derive(Debug)]
pub(crate) struct DisplacedRecoveredMvccHistory {
    _domains: Vec<MvccDomainState>,
}

impl MvccRuntime {
    /// Caller must hold exclusive, validated whole-runtime recovery admission.
    /// Every old application actor must be dead, and recovered native/current
    /// values must be ready for the same infallible outer installation.
    ///
    /// Coordinator-before-domains ordering matches MVCC GC. All fallible lock
    /// acquisition and validation happens here; neither clock nor histories
    /// change if a later outer preparation fails and this guard is dropped.
    pub(crate) fn prepare_recovered_install(
        &self,
        floor: CommitTimestamp,
    ) -> Result<PreparedRecoveredMvccInstall<'_>> {
        let coordinator = self.coordinator.prepare_recovered_install(floor)?;
        let domains = self.domains.lock_all()?;
        Ok(PreparedRecoveredMvccInstall {
            coordinator,
            domains,
        })
    }
}

impl PreparedRecoveredMvccInstall<'_> {
    /// Infallible final phase, after every other fallible recovery guard has
    /// been acquired. Empty chains make future reads use recovered current
    /// values, with implicit predecessor versions stamped at the recovered
    /// baseline. This also detaches stale pending and volatile-object histories;
    /// it does not alter native object versions, outcomes, topology or E cuts.
    pub(crate) fn install(mut self) -> DisplacedRecoveredMvccHistory {
        let displaced = DisplacedRecoveredMvccHistory {
            _domains: self
                .domains
                .iter_mut()
                .map(|state| core::mem::take(&mut **state))
                .collect(),
        };
        self.coordinator.install();
        drop(self.domains);
        displaced
    }
}

// The quarantine and recovered-install behaviour these tests drive exists
// only with persistent-offset addressing (CoordinatorState::check_admission).
#[cfg(all(test, feature = "transaction-address-offset"))]
mod tests {
    use super::*;
    use crate::runtime::transaction::mvcc::{CommitRecord, CommitState};
    use crate::runtime::transaction::{
        GlobalSnapshot, GranuleId, ObjectId, ObjectPayload, ObjectValue, TableElementSnapshot,
        TableGranuleSnapshot,
    };
    use alloc::sync::Arc;

    fn keys() -> [GranuleId; 5] {
        [
            GranuleId::TMemory {
                instance: None,
                memory_index: 0,
                granule_index: 0,
            },
            GranuleId::TMemorySize {
                instance: None,
                memory_index: 0,
            },
            GranuleId::TGlobal {
                volatile_owner: None,
                instance: None,
                global_index: 0,
            },
            GranuleId::TTable {
                instance: None,
                table_index: 0,
                granule_index: 0,
            },
            GranuleId::TTableSize {
                instance: None,
                table_index: 0,
            },
        ]
    }

    fn object() -> ObjectId {
        ObjectId { object_index: 7 }
    }

    fn payload(value: u8) -> ObjectPayload {
        ObjectPayload::Struct(vec![ObjectValue::I32(i32::from(value))])
    }

    fn table(value: u8) -> TableGranuleSnapshot {
        TableGranuleSnapshot::new(vec![TableElementSnapshot::FuncRef(usize::from(value))]).unwrap()
    }

    fn prepare_values(runtime: &MvccRuntime, commit: Arc<CommitRecord>, value: u8) -> Result<()> {
        let [memory, memory_size, global, table_key, table_size] = keys();
        let mut prepare = runtime.begin_prepare(commit)?;
        prepare.prepare_memory(memory, || Ok(vec![1]), vec![value])?;
        prepare.prepare_memory_size(memory_size, || Ok(1), u64::from(value))?;
        prepare.prepare_global(
            global,
            || Ok(GlobalSnapshot::I32(1)),
            GlobalSnapshot::I32(i32::from(value)),
        )?;
        prepare.prepare_table(table_key, || Ok(table(1)), table(value))?;
        prepare.prepare_table_size(table_size, || Ok(1), u64::from(value))?;
        prepare.prepare_object(object(), || Ok(Some(payload(1))), payload(value))?;
        Ok(())
    }

    fn old_histories(runtime: &MvccRuntime) -> Result<Arc<CommitRecord>> {
        runtime.coordinator.restore_timestamp_floor(8)?;
        let (committed, mut pending) = runtime.begin_pending_commit()?;
        prepare_values(runtime, committed, 9)?;
        assert_eq!(pending.publish()?, 9);
        // A dead workspace may leave unpublished RAM versions. Detaching them
        // must not guess the outcome of any original native publication.
        let orphan = Arc::new(CommitRecord::pending());
        prepare_values(runtime, orphan.clone(), 11)?;
        Ok(orphan)
    }

    #[test]
    fn recovered_install_same_runtime_replaces_all_ram_histories_with_native_baseline() -> Result<()>
    {
        let runtime = MvccRuntime::default();
        let orphan = old_histories(&runtime)?;
        let old_references = Arc::strong_count(&orphan);
        assert_eq!(old_references, 7);
        runtime.coordinator.quarantine_publication_waiters()?;
        let displaced = runtime.prepare_recovered_install(3)?.install();
        assert_eq!(runtime.coordinator.visible_timestamp()?, 3);
        assert_eq!(runtime.coordinator.baseline_timestamp()?, 3);
        assert_eq!(runtime.total_version_count_for_test()?, 0);
        assert_eq!(orphan.state(), CommitState::Pending);
        assert_eq!(Arc::strong_count(&orphan), old_references);

        let [memory, memory_size, global, table_key, table_size] = keys();
        let snapshot = runtime.coordinator.begin_snapshot()?;
        assert_eq!(snapshot.timestamp(), 3);
        assert_eq!(runtime.read_memory(3, memory, || Ok(vec![77]))?, vec![77]);
        assert_eq!(runtime.read_memory_size(3, memory_size, || Ok(77))?, 77);
        assert_eq!(
            runtime.read_global(3, global, || Ok(GlobalSnapshot::I32(77)))?,
            GlobalSnapshot::I32(77)
        );
        assert_eq!(
            runtime.read_table(3, table_key, || Ok(table(77)))?,
            table(77)
        );
        assert_eq!(runtime.read_table_size(3, table_size, || Ok(77))?, 77);
        assert_eq!(
            runtime.read_object(3, object(), || Ok(Some(payload(77))))?,
            Some(payload(77))
        );
        for granule in keys().into_iter().chain([GranuleId::Object {
            object_id: object(),
        }]) {
            assert_eq!(runtime.latest_committed_timestamp(granule)?, 3);
        }
        // Both locks have been released, while every displaced payload/Arc
        // remains alive for the outer installer to drop outside its own locks.
        drop(displaced);
        assert_eq!(Arc::strong_count(&orphan), 1);

        let (commit, mut pending) = runtime.begin_pending_commit()?;
        let mut prepare = runtime.begin_prepare(commit)?;
        prepare.prepare_memory(memory, || Ok(vec![77]), vec![88])?;
        prepare.prepare_global(
            global,
            || Ok(GlobalSnapshot::I32(77)),
            GlobalSnapshot::I32(88),
        )?;
        drop(prepare);
        assert_eq!(pending.publish()?, 4);
        assert_eq!(runtime.read_memory(3, memory, || Ok(vec![88]))?, vec![77]);
        assert_eq!(
            runtime.read_global(3, global, || Ok(GlobalSnapshot::I32(88)))?,
            GlobalSnapshot::I32(77)
        );
        assert_eq!(runtime.read_memory(4, memory, || Ok(vec![88]))?, vec![88]);
        snapshot.finish()?;
        Ok(())
    }

    #[test]
    fn recovered_install_refuses_live_actors_and_discard_preserves_clock_histories_and_latch()
    -> Result<()> {
        let runtime = MvccRuntime::default();
        let orphan = old_histories(&runtime)?;
        let count = runtime.total_version_count_for_test()?;
        let snapshot = runtime.coordinator.begin_snapshot()?;
        assert!(runtime.prepare_recovered_install(3).is_err());
        snapshot.finish()?;
        let (record, mut pending) = runtime.begin_pending_commit()?;
        assert_eq!(pending.reserve_timestamp()?, 10);
        assert!(runtime.prepare_recovered_install(3).is_err());
        assert_eq!(record.state(), CommitState::Pending);
        pending.abort()?;
        let gc = runtime.coordinator.begin_gc_barrier()?;
        assert!(runtime.prepare_recovered_install(3).is_err());
        drop(gc);

        runtime.coordinator.quarantine_publication_waiters()?;
        assert!(runtime.prepare_recovered_install(u64::MAX).is_err());
        drop(runtime.prepare_recovered_install(3)?);
        assert_eq!(runtime.coordinator.visible_timestamp()?, 9);
        assert_eq!(runtime.coordinator.baseline_timestamp()?, 8);
        assert_eq!(runtime.total_version_count_for_test()?, count);
        assert_eq!(orphan.state(), CommitState::Pending);
        assert!(runtime.coordinator.begin_snapshot().is_err());
        assert_eq!(
            runtime.read_global(9, keys()[2], || Ok(GlobalSnapshot::I32(77)))?,
            GlobalSnapshot::I32(9)
        );
        Ok(())
    }

    #[test]
    fn recovered_install_domain_lock_failure_changes_neither_clock_nor_histories() -> Result<()> {
        let runtime = Arc::new(MvccRuntime::default());
        let orphan = old_histories(&runtime)?;
        let references = Arc::strong_count(&orphan);
        runtime.coordinator.quarantine_publication_waiters()?;
        let poisoned = runtime.clone();
        assert!(
            std::thread::spawn(move || {
                // One shard is enough: recovery takes every shard.
                let _domains = poisoned.domains.lock_shard(super::super::DOMAIN_SHARDS - 1).unwrap();
                panic!("poison recovery domain lock");
            })
            .join()
            .is_err()
        );
        let error = runtime.prepare_recovered_install(3).unwrap_err();
        assert!(error.to_string().contains("domain lock is poisoned"));
        assert_eq!(runtime.coordinator.visible_timestamp()?, 9);
        assert_eq!(runtime.coordinator.baseline_timestamp()?, 8);
        assert!(runtime.coordinator.begin_snapshot().is_err());
        assert_eq!(Arc::strong_count(&orphan), references);
        assert_eq!(orphan.state(), CommitState::Pending);
        Ok(())
    }

    #[test]
    fn recovered_install_fresh_runtime_uses_zero_nonobject_baseline() -> Result<()> {
        let runtime = MvccRuntime::default();
        let displaced = runtime.prepare_recovered_install(0)?.install();
        assert_eq!(runtime.coordinator.visible_timestamp()?, 0);
        assert_eq!(runtime.coordinator.baseline_timestamp()?, 0);
        assert_eq!(runtime.total_version_count_for_test()?, 0);
        assert_eq!(
            runtime.read_global(0, keys()[2], || Ok(GlobalSnapshot::I32(77)))?,
            GlobalSnapshot::I32(77)
        );
        drop(displaced);
        let (_, mut pending) = runtime.begin_pending_commit()?;
        assert_eq!(pending.publish()?, 1);
        Ok(())
    }
}
