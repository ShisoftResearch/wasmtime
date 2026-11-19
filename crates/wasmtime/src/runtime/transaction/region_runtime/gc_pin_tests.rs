// The GC E pin lifecycle over the in-place home version store (Undo).
use crate::runtime::transaction::ObjectId;
use crate::runtime::transaction::region_runtime::{RetainedGcAdmission, TransactionRegionRuntime};
use std::sync::Arc;
use crate::runtime::transaction::home_versions::HomeLoc;
use crate::runtime::transaction::version_chain::CommitRecord;

fn id(index: u64) -> ObjectId {
    ObjectId { object_index: index }
}

/// One committed overwrite of `object` after `e`: a pending entry, then the
/// commit and publish a successful Undo commit performs. Without MVCC the
/// store's clock stamps it and the collapsed chain goes at once; with MVCC
/// the coordinator stamps it and the chain stays for certification.
fn overwrite(runtime: &TransactionRegionRuntime, object: ObjectId) {
    let store = runtime.home_versions().unwrap();
    #[cfg(feature = "transaction-mvcc")]
    {
        let mvcc = runtime.visibility().runtime().clone();
        let (commit, mut pending) = mvcc.begin_pending_commit().unwrap();
        store
            .register_pre_image(&commit, object, HomeLoc::default(), Arc::from(vec![1u8; 16]))
            .unwrap();
        pending.publish().unwrap();
        store.publish_object(object).unwrap();
    }
    #[cfg(not(feature = "transaction-mvcc"))]
    {
        let commit = Arc::new(CommitRecord::pending());
        store
            .register_pre_image(&commit, object, HomeLoc::default(), Arc::from(vec![1u8; 16]))
            .unwrap();
        commit.commit(store.next_stamp()).unwrap();
        store.publish_object(object).unwrap();
        store.release_collapsed_object(object);
    }
}

/// The stamp an E cut takes now.
fn clock(runtime: &TransactionRegionRuntime) -> crate::runtime::transaction::home_versions::Stamp {
    #[cfg(feature = "transaction-mvcc")]
    return runtime.visibility().visible_timestamp().unwrap();
    #[cfg(not(feature = "transaction-mvcc"))]
    runtime.home_versions().unwrap().clock_now()
}

fn pins(runtime: &TransactionRegionRuntime) -> usize {
    runtime.home_gc_pins().unwrap().len()
}

fn held(runtime: &TransactionRegionRuntime) -> bool {
    !runtime.home_versions().unwrap().is_drained()
}

#[test]
fn pin_needs_exclusive_admission() {
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    assert!(runtime.pin_gc_e_view(1).is_err());
    assert_eq!(pins(&runtime), 0);
}

#[test]
fn pin_holds_pre_images_and_the_cycle_end_releases_it() {
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let gc = runtime.begin_durable_gc_with_policy().unwrap();
    let (_store, e) = runtime.pin_gc_e_view(9).unwrap().unwrap();
    assert_eq!(e, clock(&runtime));
    assert_eq!(runtime.gc_e_pin_stamp(), Some(e));
    runtime.set_durable_gc_pending(true).unwrap();
    // Still pinned while the cycle runs.
    assert_eq!(pins(&runtime), 1);
    overwrite(&runtime, id(3));
    assert!(held(&runtime));
    // Exit: the cycle ended without a Finalized transition (completed
    // quiescent cycle, abandoned capture, error before any publication).
    runtime.set_durable_gc_pending(false).unwrap();
    assert_eq!(pins(&runtime), 0);
    assert!(!held(&runtime), "the released pin left pre-images behind");
    let counters = runtime.home_store_counters().unwrap();
    assert!(counters.gc_pin_duration_ns > 0);
    drop(gc);
}

#[test]
fn finalized_releases_the_pin_and_drains_the_store() {
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let gc = runtime.begin_durable_gc_with_policy().unwrap();
    runtime.pin_gc_e_view(2).unwrap().unwrap();
    runtime.set_durable_gc_pending(true).unwrap();
    runtime
        .set_retained_gc_admission(RetainedGcAdmission::ExclusiveTrace)
        .unwrap();
    overwrite(&runtime, id(1));
    overwrite(&runtime, id(2));
    assert!(held(&runtime));
    // Opening and closing admission around marking keeps the pin.
    runtime
        .set_retained_gc_admission(RetainedGcAdmission::OpenTrace)
        .unwrap();
    runtime.close_retained_gc_admission().unwrap();
    assert_eq!(pins(&runtime), 1);
    assert!(held(&runtime));
    runtime
        .set_retained_gc_admission(RetainedGcAdmission::Finalized)
        .unwrap();
    assert_eq!(pins(&runtime), 0);
    assert!(!held(&runtime));
    // Compaction may now run; the gate agrees.
    runtime.ensure_home_versions_drained().unwrap();
    // A second release is a no-op.
    assert!(!runtime.release_gc_e_pin().unwrap());
    runtime.set_durable_gc_pending(false).unwrap();
    drop(gc);
}

#[test]
fn a_new_capture_replaces_a_pin_left_by_an_abandoned_cycle() {
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let gc = runtime.begin_durable_gc_with_policy().unwrap();
    runtime.pin_gc_e_view(4).unwrap().unwrap();
    overwrite(&runtime, id(1));
    // The first cycle was dropped by an error return: no exit hook ran. The
    // next capture must not stack a second pin.
    let (_, e2) = runtime.pin_gc_e_view(5).unwrap().unwrap();
    assert_eq!(pins(&runtime), 1);
    assert_eq!(runtime.gc_e_pin_stamp(), Some(e2));
    runtime.release_gc_e_pin().unwrap();
    assert_eq!(pins(&runtime), 0);
    assert!(!held(&runtime));
    drop(gc);
}

#[test]
fn compaction_gate_refuses_while_the_store_holds_entries() {
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let gc = runtime.begin_durable_gc_with_policy().unwrap();
    runtime.pin_gc_e_view(6).unwrap().unwrap();
    runtime.ensure_home_versions_drained().expect_err("a GC pin is held");
    overwrite(&runtime, id(1));
    runtime.release_gc_pin_for_test_without_drain();
    runtime
        .ensure_home_versions_drained()
        .expect_err("a pre-image is still held");
    runtime.drain_home_versions_after_unpin(true);
    runtime.ensure_home_versions_drained().unwrap();
    drop(gc);
}

#[test]
fn recovery_reset_drops_pending_entries_and_pins() {
    // A commit whose commit point was attempted leaves its entry pending on
    // purpose (outcome unknown). Recovery runs under the recovery admission
    // with the durable log authoritative, so it resets instead of checking.
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let gc = runtime.begin_durable_gc_with_policy().unwrap();
    runtime.pin_gc_e_view(8).unwrap().unwrap();
    let store = runtime.home_versions().unwrap().clone();
    let pending = Arc::new(CommitRecord::pending());
    store
        .register_pre_image(&pending, id(7), HomeLoc::default(), Arc::from(vec![2u8; 32]))
        .unwrap();
    assert_eq!(store.chain_len(id(7)), 2);
    assert!(held(&runtime));
    runtime.reset_home_versions_for_recovery().unwrap();
    assert_eq!(store.chain_len(id(7)), 0);
    assert_eq!(pins(&runtime), 0);
    assert!(!held(&runtime));
    assert_eq!(runtime.home_store_counters().unwrap().store_resets, 1);
    runtime.ensure_home_versions_drained().unwrap();
    drop(gc);
}
