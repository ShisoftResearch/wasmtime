//! Diagnostic physical selection against genuine registered MVCC snapshots.
//!
//! This is deliberately below the Wasm permission/CC endpoint. It reuses real
//! snapshot registrations, User admission, collective scopes and selectors; it
//! creates neither timestamps nor physical authority from caller-supplied data.
use crate::prelude::*;
use crate::runtime::transaction::chain_test_api::offset_forward_chain_publications_for_test;
use crate::runtime::transaction::direct_address::{DirectRef, PersistentDirectRef};
use crate::runtime::transaction::mvcc::SnapshotRegistration;
use crate::runtime::transaction::object_heap::{
    ObjectRecordProjection, TxObjectHeader, project_object_record,
};
use crate::runtime::transaction::object_value::{ObjectRead, ObjectValue, ObjectValueAbi};
use crate::runtime::transaction::persist::direct_address::user_read::{
    DirectCollectiveFacts, DirectUserAddressSpace,
};
use crate::runtime::transaction::persist::direct_address::{
    DirectObjectReadResult, DirectObjectValue,
};
use crate::runtime::transaction::region_runtime::{
    TransactionRegionRuntime, UserTransactionRegionPermit,
};
use crate::runtime::transaction::visibility::TransactionVisibility;
use crate::{
    Store, TransactionAddressingMode, TransactionBuildComponents, TransactionVisibilityMode,
};
use core::marker::PhantomData;
use std::hint::black_box;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

/// Only authentic snapshots captured before/after setup updates can be selected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapshotReadSelection {
    Old,
    Current,
}

/// Owned, non-authorizing provenance; no mapped pointers escape the session.
#[derive(Clone, Debug)]
pub struct SnapshotReadInfo {
    pub old_timestamp: u64,
    pub current_timestamp: u64,
    pub selected_timestamp: u64,
    pub initial_raw_reference: u64,
    pub object_id: u64,
    pub committed_updates: u32,
    pub expected_value: i64,
}

/// A genuine old snapshot, retained while the owning Store commits updates.
/// Not Send/Sync: this supplement is confined to one host thread.
pub struct SnapshotReadProbe {
    runtime: TransactionRegionRuntime,
    old: SnapshotRegistration,
    initial: PersistentDirectRef,
    object_id: u64,
    _single_thread: PhantomData<Rc<()>>,
}

/// Protected selection session. The Store borrow prevents host mutation or
/// dropping/reconfiguring that Store while this session performs native reads.
pub struct SnapshotReadSession<'a, T: 'static> {
    store: &'a mut Store<T>,
    reader: DirectUserAddressSpace,
    collective: DirectCollectiveFacts,
    permit: Arc<UserTransactionRegionPermit>,
    probe: SnapshotReadProbe,
    current: SnapshotRegistration,
    info: SnapshotReadInfo,
}

#[derive(Clone, Debug)]
pub struct SnapshotReadBatch {
    pub elapsed_ns: u64,
    pub iterations: u64,
    pub checksum: u64,
    pub expected_checksum: u64,
    pub mechanism_counts: Option<Vec<(&'static str, u64)>>,
}

fn no_gc<T: 'static>(store: &Store<T>) -> Result<()> {
    let gc = store.transaction_persistent_gc_status();
    ensure!(
        !gc.enabled
            && gc.maintenance_calls == 0
            && gc.completed_cycles == 0
            && gc.last_error.is_none(),
        "snapshot read supplement requires disabled, untouched persistent GC: {gc:?}"
    );
    Ok(())
}

impl SnapshotReadProbe {
    /// Call immediately after the minimal fixture's seed commit, before updates.
    /// Rejects any graph except one scalar-i64 struct containing exactly 7.
    pub fn register_after_seed<T: 'static>(store: &mut Store<T>) -> Result<Self> {
        let build = TransactionBuildComponents::compiled();
        ensure!(
            build.addressing == TransactionAddressingMode::PersistentOffset
                && build.visibility == TransactionVisibilityMode::Mvcc,
            "snapshot probe requires offset addressing and MVCC"
        );
        no_gc(store)?;
        let runtime = {
            let state = store.transaction_state();
            ensure!(
                state.active_transaction().is_none(),
                "snapshot registration requires host boundary"
            );
            state
                .shared_region_runtime_for_publication()
                .context("snapshot probe requires native shared storage")?
                .clone()
        };
        // This is a real current registration, not a timestamp chosen by us.
        // On any later validation failure its Drop unregisters automatically.
        let old = runtime.visibility().begin_snapshot()?;
        let observation = offset_forward_chain_publications_for_test(store)?;
        ensure!(
            observation.objects.len() == 1 && observation.roots.len() == 1,
            "snapshot probe requires one reachable object and one persistent root"
        );
        let object = &observation.objects[0];
        ensure!(
            object.stored_references.is_empty(),
            "snapshot fixture contains reference fields"
        );
        let header = TxObjectHeader::read_from_prefix(&object.record_bytes)?;
        let ObjectRecordProjection::Payload { offset, elements } =
            project_object_record(header, None, ObjectRead::Payload)?
        else {
            bail!("snapshot fixture must have scalar struct payload")
        };
        ensure!(
            elements == 1 && object.record_bytes.len() == offset + 20,
            "snapshot fixture must have exactly one ABI slot"
        );
        let slot = &object.record_bytes[offset..];
        let value = ObjectValueAbi::from_parts(
            u32::from_le_bytes(slot[..4].try_into().unwrap()),
            u64::from_le_bytes(slot[4..12].try_into().unwrap()),
            u64::from_le_bytes(slot[12..20].try_into().unwrap()),
        )?
        .to_object_value()?;
        ensure!(
            matches!(value, ObjectValue::I64(7)),
            "snapshot fixture's initial field must be i64 7"
        );
        let DirectRef::Persistent(initial) = DirectRef::decode(object.physical.raw_reference)?
        else {
            bail!("snapshot fixture lacks a persistent physical child")
        };
        Ok(Self {
            runtime,
            old,
            initial,
            object_id: object.object_id,
            _single_thread: PhantomData,
        })
    }

    pub fn old_timestamp(&self) -> u64 {
        self.old.timestamp()
    }

    /// After real setup commits, retain both authentic registrations and acquire
    /// actual source protection. No scope, raw timestamp or admission is forged.
    pub fn prepare<'a, T: 'static>(
        self,
        store: &'a mut Store<T>,
        selection: SnapshotReadSelection,
        committed_updates: u32,
    ) -> Result<SnapshotReadSession<'a, T>> {
        ensure!(
            [0, 1, 8, 64].contains(&committed_updates),
            "unsupported update count"
        );
        no_gc(store)?;
        let reader = {
            let state = store.transaction_state();
            ensure!(
                state.active_transaction().is_none(),
                "snapshot preparation requires host boundary"
            );
            let owning = state
                .shared_region_runtime_for_publication()
                .context("snapshot Store no longer has native storage")?;
            ensure!(
                self.runtime.same_instance(owning),
                "snapshot probe belongs to another runtime"
            );
            state
                .durable_log
                .direct_user_address_space(self.runtime.clone())?
        };
        let current = self.runtime.visibility().begin_snapshot()?;
        ensure!(
            current.timestamp() >= self.old.timestamp(),
            "MVCC timestamp moved backwards"
        );
        ensure!(
            committed_updates == 0 || current.timestamp() > self.old.timestamp(),
            "updates did not advance MVCC visible timestamp"
        );
        let selected_timestamp = match selection {
            SnapshotReadSelection::Old => self.old.timestamp(),
            SnapshotReadSelection::Current => current.timestamp(),
        };
        let info = SnapshotReadInfo {
            old_timestamp: self.old.timestamp(),
            current_timestamp: current.timestamp(),
            selected_timestamp,
            initial_raw_reference: self.initial.as_raw(),
            object_id: self.object_id,
            committed_updates,
            expected_value: if selection == SnapshotReadSelection::Old {
                7
            } else {
                7 + i64::from(committed_updates)
            },
        };
        let permit = Arc::new(self.runtime.begin_user_transaction_region()?);
        // A nonce only binds private collective facts; it is not a timestamp or
        // authority. Each reader/permit/facts tuple is freshly created here.
        let collective = reader
            .begin_collective(&permit, 1)?
            .context("snapshot supplement requires collective source admission")?;
        Ok(SnapshotReadSession {
            store,
            reader,
            collective,
            permit,
            probe: self,
            current,
            info,
        })
    }

    /// Optional explicit cancellation before prepare. Drop also unregisters.
    pub fn finish(self) -> Result<()> {
        self.old.finish()
    }
}

impl<T: 'static> SnapshotReadSession<'_, T> {
    pub fn info(&self) -> &SnapshotReadInfo {
        &self.info
    }

    fn read_one(&self) -> Result<i64> {
        let scope = self
            .reader
            .collective_scope(&self.permit, &self.collective, 1)?;
        let selected = scope
            .select_version_from(
                scope.resolve(self.probe.initial)?,
                self.info.selected_timestamp,
            )?
            .context("registered snapshot has no visible child")?;
        let DirectObjectReadResult::Value(DirectObjectValue::Value(ObjectValue::I64(value))) =
            selected.read(ObjectRead::StructField(0))?
        else {
            bail!("snapshot child is not scalar i64")
        };
        ensure!(
            value == self.info.expected_value,
            "snapshot oracle: {value} != {}",
            self.info.expected_value
        );
        Ok(value)
    }

    /// One actual selector/read outside the measured batch. May install the
    /// selector's normal forward shortcut; no shortcut is installed by harness.
    pub fn warmup(&self) -> Result<i64> {
        self.read_one()
    }

    /// One clock around existing resolve -> select -> scalar projection calls.
    /// Scope construction and authentic admission are outside the batch timer.
    /// It intentionally does not reuse endpoint borrowed-view selection caches.
    pub fn measure_batch(&mut self, iterations: u64) -> Result<SnapshotReadBatch> {
        ensure!(
            iterations > 0 && iterations <= 1_000_000_000,
            "invalid snapshot iterations"
        );
        no_gc(self.store)?;
        let scope = self
            .reader
            .collective_scope(&self.permit, &self.collective, 1)?;
        measured_repeated(iterations, self.info.expected_value as u64, || {
            let selected = scope
                .select_version_from(
                    scope.resolve(black_box(self.probe.initial))?,
                    black_box(self.info.selected_timestamp),
                )?
                .context("snapshot child is not visible")?;
            let DirectObjectReadResult::Value(DirectObjectValue::Value(ObjectValue::I64(value))) =
                selected.read(ObjectRead::StructField(0))?
            else {
                bail!("snapshot field ceased to be i64")
            };
            Ok(value as u64)
        })
    }

    /// Existing fast admission validation using this session's actual permit.
    pub fn measure_admission_batch(&self, iterations: u64) -> Result<SnapshotReadBatch> {
        no_gc(self.store)?;
        measured_repeated(iterations, 1, || {
            self.probe
                .runtime
                .validate_user_admission_fast(black_box(self.permit.as_ref()))?;
            Ok(1)
        })
    }

    /// Resolve the initial canonical frame; no version selection or projection.
    pub fn measure_resolve_batch(&self, iterations: u64) -> Result<SnapshotReadBatch> {
        no_gc(self.store)?;
        let scope = self
            .reader
            .collective_scope(&self.permit, &self.collective, 1)?;
        measured_repeated(iterations, self.info.object_id, || {
            Ok(scope
                .resolve(black_box(self.probe.initial))?
                .identity()
                .object_index)
        })
    }

    /// Select once before timing/counts, then use the protected record's existing
    /// safe projection helper (including mapping locks), not a borrowed decoder.
    pub fn measure_project_batch(&self, iterations: u64) -> Result<SnapshotReadBatch> {
        no_gc(self.store)?;
        let scope = self
            .reader
            .collective_scope(&self.permit, &self.collective, 1)?;
        let selected = scope
            .select_version_from(
                scope.resolve(self.probe.initial)?,
                self.info.selected_timestamp,
            )?
            .context("snapshot child is not visible")?;
        measured_repeated(iterations, self.info.expected_value as u64, || {
            let DirectObjectReadResult::Value(DirectObjectValue::Value(ObjectValue::I64(value))) =
                selected.read(ObjectRead::StructField(0))?
            else {
                bail!("selected field is not i64")
            };
            Ok(value as u64)
        })
    }

    /// Independent final native oracle, outside measurement.
    pub fn validate(&self) -> Result<i64> {
        no_gc(self.store)?;
        self.read_one()
    }

    /// Release collective/source protection first, then unregister snapshots
    /// through their actual finish API. Error paths retain Drop cleanup.
    pub fn finish(self) -> Result<()> {
        let Self {
            store,
            reader,
            collective,
            permit,
            probe,
            current,
            info: _,
        } = self;
        drop(collective);
        drop(reader);
        drop(permit);
        let current_result = current.finish();
        let old_result = probe.finish();
        no_gc(store)?;
        current_result?;
        old_result
    }
}

// One timer/count interval per repeated-operation batch. Setup stays outside;
// cleanup executes even if an operation/oracle fails. No per-stage clocks.
fn measured_repeated(
    iterations: u64,
    expected_value: u64,
    mut operation: impl FnMut() -> Result<u64>,
) -> Result<SnapshotReadBatch> {
    ensure!(
        iterations > 0 && iterations <= 1_000_000_000,
        "invalid batch iterations"
    );
    #[cfg(feature = "transaction-read-counts")]
    super::start();
    let started = Instant::now();
    let outcome: Result<u64> = (|| {
        let mut checksum = 0u64;
        for _ in 0..iterations {
            let value = operation()?;
            ensure!(
                value == expected_value,
                "per-operation checksum factor mismatch"
            );
            checksum = checksum.wrapping_add(black_box(value));
        }
        Ok(checksum)
    })();
    let elapsed_ns = started.elapsed().as_nanos().try_into()?;
    #[cfg(feature = "transaction-read-counts")]
    let mechanism_counts = Some(super::finish());
    #[cfg(not(feature = "transaction-read-counts"))]
    let mechanism_counts = None;
    let checksum = outcome?;
    let expected_checksum = expected_value.wrapping_mul(iterations);
    ensure!(checksum == expected_checksum, "batch checksum mismatch");
    Ok(SnapshotReadBatch {
        elapsed_ns,
        iterations,
        checksum,
        expected_checksum,
        mechanism_counts,
    })
}
