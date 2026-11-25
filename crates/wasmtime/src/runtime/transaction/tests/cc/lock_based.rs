use super::*;
// These tests call `ConcurrencyControl` members on the policy type itself.
use crate::runtime::transaction::concurrency::ConcurrencyControl;

#[test]
fn shared_region_runtime_conflict_abort_before_terminal_commit_frees_active_allocations() {
    use std::sync::mpsc;
    use std::thread;

    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let (owned_tx, owned_rx) = mpsc::channel();
    let (preempted_tx, preempted_rx) = mpsc::channel();

    let younger_runtime = runtime.clone();
    let younger = thread::spawn(move || {
        let mut objects = ObjectTable::default();
        let allocated = objects.allocate_struct(vec![ObjectValue::I32(99)]).unwrap();
        let mut state = TransactionState::default();
        state.shared_region_runtime = Some(younger_runtime);
        state
            .enter_transaction(TransactionId::from_raw(100_001))
            .unwrap();
        state.record_allocated_object(allocated).unwrap();
        state.stage_global(0, GlobalSnapshot::I32(100)).unwrap();
        owned_tx.send(()).unwrap();
        preempted_rx.recv().unwrap();

        let error = state
            .begin_terminal_commit_with_cleanup_for_test(&mut objects)
            .unwrap_err();
        assert!(error.to_string().contains("conflict-aborted"), "{error:?}");
        assert_eq!(state.active_transaction(), None);
        assert!(objects.kind(allocated).is_err());
    });

    owned_rx.recv().unwrap();
    let older_runtime = runtime.clone();
    let older = thread::spawn(move || {
        let mut state = TransactionState::default();
        state.shared_region_runtime = Some(older_runtime);
        state.enter_transaction(TransactionId::from_raw(1)).unwrap();
        state.stage_global(0, GlobalSnapshot::I32(200)).unwrap();
        preempted_tx.send(()).unwrap();
        state.abort().unwrap();
    });

    younger.join().unwrap();
    older.join().unwrap();
}

#[test]
fn transactional_segment_reads_and_drops_conflict_across_transaction_ids() {
    clear_current_thread_transaction_for_test();
    let mut state = TransactionState::default();
    let owner = Some(InstanceId::from_u32(9));
    let older = TransactionId::from_raw(1);
    let younger = TransactionId::from_raw(100_001);

    state.enter_transaction(younger).unwrap();
    assert!(!state.acquire_tdata_read_owned(owner, 2).unwrap());
    state.restore_transaction(None).unwrap();

    state.enter_transaction(older).unwrap();
    assert!(state.stage_tdata_drop_owned(owner, 2).unwrap());
    state.complete_commit().unwrap();

    state.restore_transaction(Some(younger)).unwrap();
    let error = state.acquire_tdata_read_owned(owner, 2).unwrap_err();
    assert!(
        error.to_string().contains("transaction read conflict"),
        "{error:?}"
    );
    state.abort().unwrap();

    state.enter_transaction(older).unwrap();
    assert!(!state.acquire_telem_read_owned(owner, 5).unwrap());
    state.restore_transaction(None).unwrap();

    state.enter_transaction(younger).unwrap();
    assert!(state.stage_telem_drop_owned(owner, 5).unwrap());
    state.complete_commit().unwrap();

    state.restore_transaction(Some(older)).unwrap();
    let error = state.acquire_telem_read_owned(owner, 5).unwrap_err();
    assert!(
        error.to_string().contains("transaction read conflict"),
        "{error:?}"
    );
    state.abort().unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn native_active_transaction_segments_keep_logical_granule_identities() {
    clear_current_thread_transaction_for_test();
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory $memory 1)
              (ttable $table 2 tfuncref)
              (tfunc $target)
              (tdata $data0 (tmemory $memory) (i32.const 0) "A")
              (tdata $data1 (tmemory $memory) (i32.const 1) "B")
              (telem $elem0 (ttable $table) (i32.const 0) tfunc $target)
              (telem $elem1 (ttable $table) (i32.const 1) tfunc $target)
              (tfunc (export "drop0")
                (tdata.drop $data0)
                (telem.drop $elem0))
              (tfunc (export "drop1")
                (tdata.drop $data1)
                (telem.drop $elem1)))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let drop0 = instance
        .get_typed_func::<(), ()>(&mut store, "drop0")
        .unwrap();
    let drop1 = instance
        .get_typed_func::<(), ()>(&mut store, "drop1")
        .unwrap();
    let owner = Some(instance.id());

    let first = TransactionId::from_raw(71);
    store
        .transaction_state_mut()
        .enter_transaction(first)
        .unwrap();
    drop0.call(&mut store, ()).unwrap();
    assert!(
        store
            .transaction_state()
            .owns_granule_write(tdata_granule_id(owner, 0)),
        "active tdata must retain its logical segment identity"
    );
    assert!(
        store
            .transaction_state()
            .owns_granule_write(telem_granule_id(owner, 0)),
        "active telem must retain its logical segment identity"
    );
    store
        .transaction_state_mut()
        .restore_transaction(None)
        .unwrap();

    let second = TransactionId::from_raw(72);
    store
        .transaction_state_mut()
        .enter_transaction(second)
        .unwrap();
    drop1.call(&mut store, ()).unwrap();
    assert!(
        store
            .transaction_state()
            .owns_granule_write(tdata_granule_id(owner, 1)),
        "distinct active tdata must use a distinct logical granule"
    );
    assert!(
        store
            .transaction_state()
            .owns_granule_write(telem_granule_id(owner, 1)),
        "distinct active telem must use a distinct logical granule"
    );
    store.transaction_state_mut().abort().unwrap();

    store
        .transaction_state_mut()
        .restore_transaction(Some(first))
        .unwrap();
    store.transaction_state_mut().abort().unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn native_tarray_data_load_takes_source_segment_write_ownership() {
    clear_current_thread_transaction_for_test();
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray i8))
              (tdata $data "A")
              (tfunc (export "load")
                (drop
                  (tarray.new_data $a $data
                    (i32.const 0) (i32.const 1))))
              (tfunc (export "drop") (tdata.drop $data)))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let load = instance
        .get_typed_func::<(), ()>(&mut store, "load")
        .unwrap();
    let drop = instance
        .get_typed_func::<(), ()>(&mut store, "drop")
        .unwrap();
    let owner = Some(instance.id());
    let older = TransactionId::from_raw(1);
    let younger = TransactionId::from_raw(2);

    store
        .transaction_state_mut()
        .enter_transaction(younger)
        .unwrap();
    load.call(&mut store, ()).unwrap();
    assert!(
        store
            .transaction_state()
            .owns_granule_write(tdata_granule_id(owner, 0)),
        "tarray data loads must take write ownership after their bounds read"
    );
    store
        .transaction_state_mut()
        .restore_transaction(None)
        .unwrap();

    store
        .transaction_state_mut()
        .enter_transaction(older)
        .unwrap();
    drop.call(&mut store, ()).unwrap();
    assert!(
        !store.transaction_state().transaction_is_open(younger),
        "the older segment writer must abort the younger tarray-data owner"
    );
    store.transaction_state_mut().abort().unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn native_transaction_init_checks_destination_before_source_segment() {
    clear_current_thread_transaction_for_test();
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $bytes (tarray (mut i8)))
              (type $refs (tarray (mut (tref null $bytes))))
              (tmemory 1)
              (tdata $data "A")
              (telem $elem (tref null $bytes)
                (tarray.new_fixed $bytes 1 (i32.const 1)))

              (tfunc (export "own-data")
                (drop
                  (tarray.new_data $bytes $data
                    (i32.const 0) (i32.const 1))))
              (tfunc (export "own-elem") (telem.drop $elem))

              (tfunc (export "tmemory-oob")
                (tmemory.init $data
                  (i32.const 65536) (i32.const 0) (i32.const 1)))
              (tfunc (export "tarray-data-oob")
                (local $array (tref $bytes))
                (local.set $array
                  (tarray.new_default $bytes (i32.const 1)))
                (tarray.init_data $bytes $data
                  (tref.cast_write (local.get $array))
                  (i32.const 1) (i32.const 0) (i32.const 1)))
              (tfunc (export "tarray-elem-oob")
                (local $array (tref $refs))
                (local.set $array
                  (tarray.new_default $refs (i32.const 1)))
                (tarray.init_elem $refs $elem
                  (tref.cast_write (local.get $array))
                  (i32.const 1) (i32.const 0) (i32.const 1))))
        "#,
    );

    for (owner_name, oob_name) in [
        ("own-data", "tmemory-oob"),
        ("own-data", "tarray-data-oob"),
        ("own-elem", "tarray-elem-oob"),
    ] {
        let mut store = crate::Store::new(&engine, ());
        let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
        let own = instance
            .get_typed_func::<(), ()>(&mut store, owner_name)
            .unwrap();
        let oob = instance
            .get_typed_func::<(), ()>(&mut store, oob_name)
            .unwrap();
        let older = TransactionId::from_raw(1);
        let younger = TransactionId::from_raw(2);

        store
            .transaction_state_mut()
            .enter_transaction(younger)
            .unwrap();
        own.call(&mut store, ()).unwrap();
        store
            .transaction_state_mut()
            .restore_transaction(None)
            .unwrap();

        store
            .transaction_state_mut()
            .enter_transaction(older)
            .unwrap();
        let error = format!("{:?}", oob.call(&mut store, ()).unwrap_err());
        assert!(error.contains("out of bounds"), "{oob_name}: {error}");
        assert!(
            store.transaction_state().transaction_is_open(younger),
            "{oob_name} must not acquire or conflict on its source segment after a destination OOB"
        );
        store
            .transaction_state_mut()
            .abort_transaction(younger)
            .unwrap();
    }
    clear_current_thread_transaction_for_test();
}

#[test]
fn transaction_config_default_concurrency_is_lock_based_under_feature() {
    assert_eq!(
        TransactionConfig::default().concurrency_control(),
        TransactionConcurrencyPolicy::LockBased
    );
}

#[test]
fn complete_commit_calls_policy_commit_success_hook() {
    let mut state = TransactionState::default();
    state.concurrency = ConcurrencyControlState::for_config(TransactionConcurrencyPolicy::LockBased).unwrap();
    let transaction = state.begin().unwrap();

    state.stage_global(0, GlobalSnapshot::I32(7)).unwrap();
    state.complete_commit().unwrap();

    assert_eq!(state.active_transaction(), None);
    assert_eq!(
        state.concurrency.committed_transactions_for_test().unwrap(),
        BTreeSet::from([transaction])
    );
}

#[test]
fn abort_does_not_call_policy_commit_success_hook() {
    let mut state = TransactionState::default();
    state.concurrency = ConcurrencyControlState::for_config(TransactionConcurrencyPolicy::LockBased).unwrap();
    state.begin().unwrap();

    state.stage_global(0, GlobalSnapshot::I32(7)).unwrap();
    state.abort().unwrap();

    assert_eq!(state.active_transaction(), None);
    assert!(
        state
            .concurrency
            .committed_transactions_for_test()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn commit_success_policy_hook_error_clears_active_transaction() {
    let mut state = TransactionState::default();
    state.concurrency = ConcurrencyControlState::for_config(TransactionConcurrencyPolicy::LockBased).unwrap();
    let transaction = state.begin().unwrap();

    state.stage_global(0, GlobalSnapshot::I32(7)).unwrap();
    state.concurrency.fail_commit_transaction_once_for_test();

    let error = state.complete_commit().unwrap_err();

    assert!(
        error
            .to_string()
            .contains("injected commit transaction failure"),
        "{error:?}"
    );
    assert_eq!(state.active_transaction(), None);
    assert_eq!(
        state.concurrency.committed_transactions_for_test().unwrap(),
        BTreeSet::from([transaction])
    );
}

#[test]
fn lock_based_transaction_ids_keep_separate_workspaces() {
    clear_current_thread_transaction_for_test();
    let mut state = TransactionState::default();
    let first = TransactionId::from_raw(11);
    let second = TransactionId::from_raw(22);

    assert_eq!(state.enter_transaction(first).unwrap(), None);
    assert_eq!(current_thread_transaction_for_test(), Some(first));
    state.stage_global(0, GlobalSnapshot::I32(11)).unwrap();

    assert_eq!(state.enter_transaction(second).unwrap(), Some(first));
    assert_eq!(current_thread_transaction_for_test(), Some(second));
    state.stage_global(1, GlobalSnapshot::I32(22)).unwrap();
    assert_eq!(state.staged_global_owned(None, 0), None);
    assert_eq!(
        state.staged_global_owned(None, 1),
        Some(GlobalSnapshot::I32(22))
    );

    state.restore_transaction(Some(first)).unwrap();
    assert_eq!(current_thread_transaction_for_test(), Some(first));
    assert_eq!(
        state.staged_global_owned(None, 0),
        Some(GlobalSnapshot::I32(11))
    );
    assert_eq!(state.staged_global_owned(None, 1), None);

    state.restore_transaction(None).unwrap();
    assert_eq!(state.active_transaction(), None);
    assert_eq!(current_thread_transaction_for_test(), None);
    assert!(state.transaction_is_open(first));
    assert!(state.transaction_is_open(second));
}

#[test]
fn lower_transaction_id_aborts_higher_suspended_writer() {
    clear_current_thread_transaction_for_test();
    let mut state = TransactionState::default();
    let higher = TransactionId::from_raw(100_001);
    let lower = TransactionId::from_raw(1);

    state.enter_transaction(higher).unwrap();
    state.stage_global(0, GlobalSnapshot::I32(100)).unwrap();
    state.restore_transaction(None).unwrap();
    assert!(state.transaction_is_open(higher));

    state.enter_transaction(lower).unwrap();
    state.stage_global(0, GlobalSnapshot::I32(200)).unwrap();

    assert!(!state.transaction_is_open(higher));
    assert!(state.transaction_is_open(lower));
}

#[test]
fn lower_transaction_id_aborts_higher_suspended_object_writer() {
    clear_current_thread_transaction_for_test();
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x6601, vec![ObjectValue::I32(1)])
        .unwrap();
    let mut state = TransactionState::default();
    let higher = TransactionId::from_raw(100_001);
    let lower = TransactionId::from_raw(1);

    state.enter_transaction(higher).unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(100))
        .unwrap();
    state.restore_transaction(None).unwrap();
    assert!(state.transaction_is_open(higher));

    state.enter_transaction(lower).unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(7))
        .unwrap();

    assert!(!state.transaction_is_open(higher));
    assert!(state.transaction_is_open(lower));
    assert!(state.owns_object_write(object));
    assert_eq!(
        state.read_struct_field(&mut objects, object, 0).unwrap(),
        ObjectValue::I32(7)
    );

    state.abort().unwrap();
    assert_eq!(current_thread_transaction_for_test(), None);
    assert_eq!(
        objects.payload(object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(1)])
    );
    clear_current_thread_transaction_for_test();
}

#[test]
fn object_conflict_aborted_suspended_transaction_frees_new_object_records() {
    clear_current_thread_transaction_for_test();
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x6604, vec![ObjectValue::I32(1)])
        .unwrap();
    let mut state = TransactionState::default();
    let higher = TransactionId::from_raw(100_001);
    let lower = TransactionId::from_raw(1);

    state.enter_transaction(higher).unwrap();
    let allocated = objects.allocate_struct(vec![ObjectValue::I32(99)]).unwrap();
    state.record_allocated_object(allocated).unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(100))
        .unwrap();
    state.restore_transaction(None).unwrap();
    assert_eq!(objects.live_count(), 2);

    state.enter_transaction(lower).unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();

    assert!(!state.transaction_is_open(higher));
    assert!(state.transaction_is_open(lower));
    assert_eq!(objects.live_count(), 1);
    assert!(objects.kind(allocated).is_err());
    assert_eq!(
        objects.payload(object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(1)])
    );

    state.abort().unwrap();
    assert_eq!(current_thread_transaction_for_test(), None);
    clear_current_thread_transaction_for_test();
}

#[test]
fn tmemory_conflict_aborted_allocations_are_reclaimed_before_object_commit() {
    clear_current_thread_transaction_for_test();
    let tmemory = crate::runtime::vm::TMemory::new_vmemory(1).expect("tmemory");
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();
    let higher = TransactionId::from_raw(100_001);
    let lower = TransactionId::from_raw(1);

    state.enter_transaction(higher).unwrap();
    let allocated = objects.allocate_struct(vec![ObjectValue::I32(99)]).unwrap();
    state.record_allocated_object(allocated).unwrap();
    state
        .stage_tmemory_write_for_test(0, 0, 0, &[1, 2, 3, 4], &tmemory)
        .unwrap();
    state.restore_transaction(None).unwrap();
    assert_eq!(objects.live_count(), 1);

    state.enter_transaction(lower).unwrap();
    state
        .stage_tmemory_write_for_test(0, 0, 0, &[5, 6, 7, 8], &tmemory)
        .unwrap();
    assert!(!state.transaction_is_open(higher));
    assert_eq!(objects.live_count(), 1);

    assert!(!state.commit_object_payloads(&mut objects).unwrap());
    assert_eq!(objects.live_count(), 0);
    assert!(objects.kind(allocated).is_err());

    state.abort().unwrap();
    assert_eq!(current_thread_transaction_for_test(), None);
    clear_current_thread_transaction_for_test();
}

#[test]
fn generic_commit_rejects_pending_conflict_aborted_object_allocations() {
    clear_current_thread_transaction_for_test();
    let tmemory = crate::runtime::vm::TMemory::new_vmemory(1).expect("tmemory");
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();
    let higher = TransactionId::from_raw(100_001);
    let lower = TransactionId::from_raw(1);

    state.enter_transaction(higher).unwrap();
    let allocated = objects.allocate_struct(vec![ObjectValue::I32(99)]).unwrap();
    state.record_allocated_object(allocated).unwrap();
    state
        .stage_tmemory_write_for_test(0, 0, 0, &[1, 2, 3, 4], &tmemory)
        .unwrap();
    state.restore_transaction(None).unwrap();

    state.enter_transaction(lower).unwrap();
    state
        .stage_tmemory_write_for_test(0, 0, 0, &[5, 6, 7, 8], &tmemory)
        .unwrap();
    let error = state.complete_commit().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("object-aware cleanup for conflict-aborted allocated objects"),
        "{error:?}"
    );
    assert!(state.active_transaction().is_some());

    assert!(!state.commit_object_payloads(&mut objects).unwrap());
    assert!(objects.kind(allocated).is_err());
    state.complete_commit().unwrap();
    assert_eq!(current_thread_transaction_for_test(), None);
    clear_current_thread_transaction_for_test();
}

#[test]
fn mixed_object_and_tmemory_transaction_survives_object_conflict_and_commits_both() {
    clear_current_thread_transaction_for_test();
    let mut tmemory = crate::runtime::vm::TMemory::new_vmemory(1).expect("tmemory");
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x6603, vec![ObjectValue::I32(1)])
        .unwrap();
    let mut state = TransactionState::default();
    let higher = TransactionId::from_raw(100_001);
    let lower = TransactionId::from_raw(1);
    let lower_addr = TMEMORY_GRANULE_SIZE as u64 + 8;

    state.enter_transaction(higher).unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(100))
        .unwrap();
    state
        .stage_tmemory_write_for_test(0, 0, 4, &[1, 2, 3, 4], &tmemory)
        .unwrap();
    state.restore_transaction(None).unwrap();

    state.enter_transaction(lower).unwrap();
    state
        .stage_tmemory_write_for_test(0, 0, lower_addr, &[5, 6, 7, 8], &tmemory)
        .unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(7))
        .unwrap();

    assert!(!state.transaction_is_open(higher));
    assert!(state.owns_object_write(object));
    assert!(state.owns_memory_granule_write_owned(Some(InstanceId::from_u32(0)), 0, 1));

    assert!(state.commit_tmemory_for_test(&mut tmemory).unwrap());
    assert!(state.commit_object_payloads(&mut objects).unwrap());
    state.complete_commit().unwrap();
    assert_eq!(current_thread_transaction_for_test(), None);

    assert_eq!(tmemory.read_committed(0..4).unwrap(), vec![0, 0, 0, 0]);
    let lower_range = lower_addr as usize..lower_addr as usize + 4;
    assert_eq!(
        tmemory.read_committed(lower_range).unwrap(),
        vec![5, 6, 7, 8]
    );
    assert_eq!(
        objects.payload(object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(7)])
    );
    clear_current_thread_transaction_for_test();
}

mod model_lock_based {
    use super::*;
    use proptest::prelude::*;
    use proptest::test_runner::{Config, RngSeed, TestCaseError, TestRunner};

    const MODEL_LOCK_BASED_EXHAUSTIVE_ENV: &str = "WASMTIME_TRANSACTION_LOCK_MODEL_EXHAUSTIVE";
    const MODEL_LOCK_BASED_DEFAULT_MAX_EXHAUSTIVE_LEN: usize = 3;
    const MODEL_LOCK_BASED_DEFAULT_EXHAUSTIVE_SCHEDULES: usize = 8_421;
    const MODEL_LOCK_BASED_FULL_MAX_EXHAUSTIVE_LEN: usize = 5;
    const MODEL_LOCK_BASED_FULL_EXHAUSTIVE_SCHEDULES: usize = 3_368_421;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum LockModelOp {
        Read { tx: u64, granule: u8, version: u64 },
        Write { tx: u64, granule: u8, version: u64 },
        Abort { tx: u64 },
        Release { tx: u64 },
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum LockModelErrorKind {
        ReadOwnedByOther,
        ReadVersionMismatch,
        WriteOwnedByOther,
        WriteVersionMismatch,
    }

    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    struct LockModelStep {
        error_kind: Option<LockModelErrorKind>,
        released_owner: Option<u64>,
    }

    #[derive(Clone, Debug, Default, Eq, PartialEq)]
    struct LockModelState {
        owners: BTreeMap<u8, u64>,
        owner_sets: BTreeMap<u64, BTreeSet<u8>>,
        read_versions: BTreeMap<(u64, u8), u64>,
    }

    impl LockModelErrorKind {
        fn as_actual(self) -> LockBasedConflictKindForTest {
            match self {
                Self::ReadOwnedByOther => LockBasedConflictKindForTest::ReadOwnedByOther,
                Self::ReadVersionMismatch => LockBasedConflictKindForTest::ReadVersionMismatch,
                Self::WriteOwnedByOther => LockBasedConflictKindForTest::WriteOwnedByOther,
                Self::WriteVersionMismatch => LockBasedConflictKindForTest::WriteVersionMismatch,
            }
        }
    }

    impl LockModelState {
        fn apply(&mut self, op: LockModelOp) -> LockModelStep {
            match op {
                LockModelOp::Read {
                    tx,
                    granule,
                    version,
                } => self.record_read(tx, granule, version),
                LockModelOp::Write {
                    tx,
                    granule,
                    version,
                } => self.acquire_write(tx, granule, version),
                LockModelOp::Abort { tx } | LockModelOp::Release { tx } => {
                    self.release_transaction(tx);
                    LockModelStep::default()
                }
            }
        }

        fn record_read(&mut self, tx: u64, granule: u8, version: u64) -> LockModelStep {
            let mut step = LockModelStep::default();
            if self
                .read_versions
                .get(&(tx, granule))
                .is_some_and(|current| *current != version)
            {
                step.error_kind = Some(LockModelErrorKind::ReadVersionMismatch);
                return step;
            }

            match self.resolve_writer_conflict(tx, granule, false) {
                Ok(released_owner) => step.released_owner = released_owner,
                Err(error_kind) => {
                    step.error_kind = Some(error_kind);
                    return step;
                }
            }

            self.read_versions.entry((tx, granule)).or_insert(version);

            step
        }

        fn acquire_write(&mut self, tx: u64, granule: u8, version: u64) -> LockModelStep {
            let mut step = LockModelStep::default();
            if self
                .read_versions
                .get(&(tx, granule))
                .is_some_and(|current| *current != version)
            {
                step.error_kind = Some(LockModelErrorKind::WriteVersionMismatch);
                return step;
            }

            match self.resolve_writer_conflict(tx, granule, true) {
                Ok(released_owner) => step.released_owner = released_owner,
                Err(error_kind) => {
                    step.error_kind = Some(error_kind);
                    return step;
                }
            }

            if let Some(previous_owner) = self.owners.insert(granule, tx) {
                if previous_owner != tx {
                    self.owner_sets
                        .get_mut(&previous_owner)
                        .unwrap()
                        .remove(&granule);
                    if self
                        .owner_sets
                        .get(&previous_owner)
                        .is_some_and(BTreeSet::is_empty)
                    {
                        self.owner_sets.remove(&previous_owner);
                    }
                }
            }
            self.owner_sets.entry(tx).or_default().insert(granule);
            step
        }

        fn resolve_writer_conflict(
            &mut self,
            tx: u64,
            granule: u8,
            is_write: bool,
        ) -> core::result::Result<Option<u64>, LockModelErrorKind> {
            let Some(owner) = self.owners.get(&granule).copied() else {
                return Ok(None);
            };
            if owner == tx {
                return Ok(None);
            }
            if tx < owner {
                self.release_transaction(owner);
                return Ok(Some(owner));
            }
            Err(if is_write {
                LockModelErrorKind::WriteOwnedByOther
            } else {
                LockModelErrorKind::ReadOwnedByOther
            })
        }

        fn release_transaction(&mut self, tx: u64) {
            if let Some(granules) = self.owner_sets.remove(&tx) {
                for granule in granules {
                    self.owners.remove(&granule);
                }
            }
            self.read_versions.retain(|(reader, _), _| *reader != tx);
        }

        fn assert_internal_invariants(&self) -> Result<()> {
            let owner_count: usize = self.owner_sets.values().map(BTreeSet::len).sum();
            ensure!(
                owner_count == self.owners.len(),
                "owner-set size {owner_count} does not match owner map size {}",
                self.owners.len()
            );
            for (&granule, &owner) in &self.owners {
                ensure!(
                    self.owner_sets
                        .get(&owner)
                        .is_some_and(|granules| granules.contains(&granule)),
                    "owner map says tx {owner} owns granule {granule}, but owner set disagrees"
                );
            }
            for (&tx, granules) in &self.owner_sets {
                ensure!(
                    !granules.is_empty(),
                    "owner set for tx {tx} should not be empty"
                );
                for &granule in granules {
                    ensure!(
                        self.owners.get(&granule) == Some(&tx),
                        "owner set says tx {tx} owns granule {granule}, but owner map disagrees"
                    );
                }
            }
            Ok(())
        }
    }

    fn model_tx(tx: u64) -> TransactionId {
        TransactionId::from_raw(tx)
    }

    fn model_granule(granule: u8) -> GranuleId {
        GranuleId::TMemory {
            instance: Some(1),
            memory_index: 0,
            granule_index: u64::from(granule),
        }
    }

    fn decode_model_granule(granule: GranuleId) -> Result<u8> {
        let GranuleId::TMemory {
            instance: Some(1),
            memory_index: 0,
            granule_index,
        } = granule
        else {
            bail!("unexpected lock model granule in snapshot: {granule:?}");
        };
        let granule =
            u8::try_from(granule_index).context("lock model granule index does not fit u8")?;
        ensure!(
            granule <= 1,
            "lock model granule index {granule} is outside the Wave 5 domain"
        );
        Ok(granule)
    }

    fn snapshot_lock_state(snapshot: &LockBasedSnapshotForTest) -> Result<LockModelState> {
        let mut state = LockModelState::default();
        for (&granule, &owner) in &snapshot.owners {
            let granule = decode_model_granule(granule)?;
            let owner = owner.as_raw();
            state.owners.insert(granule, owner);
            state.owner_sets.entry(owner).or_default().insert(granule);
        }
        for (&(reader, granule), &version) in &snapshot.read_versions {
            let reader = reader.as_raw();
            let granule = decode_model_granule(granule)?;
            state.read_versions.insert((reader, granule), version);
        }
        state.assert_internal_invariants()?;
        Ok(state)
    }

    fn apply_lock_model_op(
        locks: &mut LockBased,
        op: LockModelOp,
    ) -> Option<LockBasedConflictKindForTest> {
        match op {
            LockModelOp::Read {
                tx,
                granule,
                version,
            } => locks
                .record_read_result_for_test(model_tx(tx), model_granule(granule), version)
                .err()
                .map(|error| error),
            LockModelOp::Write {
                tx,
                granule,
                version,
            } => locks
                .acquire_write_result_for_test(model_tx(tx), model_granule(granule), version)
                .err()
                .map(|error| error),
            LockModelOp::Abort { tx } => {
                locks.abort_for_test(model_tx(tx));
                None
            }
            LockModelOp::Release { tx } => {
                locks.release_transaction(model_tx(tx));
                None
            }
        }
    }

    fn assert_lock_step(
        prefix: &[LockModelOp],
        op: LockModelOp,
        before: &LockModelState,
        after: &LockModelState,
        step: LockModelStep,
        actual_error: Option<LockBasedConflictKindForTest>,
    ) -> Result<()> {
        if let Some(error_kind) = step.error_kind {
            let actual_error =
                actual_error.context("real LockBased op succeeded when model expected error")?;
            ensure!(
                actual_error == error_kind.as_actual(),
                "schedule prefix {prefix:?} expected error {:?}, got {:?}",
                error_kind.as_actual(),
                actual_error
            );
        } else {
            ensure!(
                actual_error.is_none(),
                "schedule prefix {prefix:?} unexpectedly failed with {actual_error:?}"
            );
        }

        if let Some(released_owner) = step.released_owner {
            ensure!(
                !after.owner_sets.contains_key(&released_owner),
                "schedule prefix {prefix:?} should release tx {released_owner} ownership"
            );
            ensure!(
                after.owners.values().all(|owner| *owner != released_owner),
                "schedule prefix {prefix:?} still shows tx {released_owner} in owner map"
            );
            ensure!(
                after
                    .read_versions
                    .keys()
                    .all(|(reader, _)| *reader != released_owner),
                "schedule prefix {prefix:?} still shows tx {released_owner} in read set"
            );
        }

        match op {
            LockModelOp::Abort { tx } | LockModelOp::Release { tx } => {
                ensure!(
                    !after.owner_sets.contains_key(&tx),
                    "schedule prefix {prefix:?} should clear owner set for tx {tx}"
                );
                ensure!(
                    after.owners.values().all(|owner| *owner != tx),
                    "schedule prefix {prefix:?} should clear owner map entries for tx {tx}"
                );
                ensure!(
                    after.read_versions.keys().all(|(reader, _)| *reader != tx),
                    "schedule prefix {prefix:?} should clear read versions for tx {tx}"
                );
            }
            LockModelOp::Read { tx, granule, .. } => {
                if step.error_kind == Some(LockModelErrorKind::ReadOwnedByOther) {
                    ensure!(
                        after.owners.get(&granule) == before.owners.get(&granule),
                        "schedule prefix {prefix:?} should not change owner on failed read conflict"
                    );
                }
                if step.error_kind == Some(LockModelErrorKind::ReadVersionMismatch) {
                    ensure!(
                        before.read_versions.get(&(tx, granule))
                            == after.read_versions.get(&(tx, granule)),
                        "schedule prefix {prefix:?} should preserve the original read version on mismatch"
                    );
                    ensure!(
                        after.owners == before.owners,
                        "schedule prefix {prefix:?} should preserve ownership on a stale read"
                    );
                }
            }
            LockModelOp::Write { tx, granule, .. } => {
                if step.error_kind == Some(LockModelErrorKind::WriteOwnedByOther) {
                    ensure!(
                        after.owners.get(&granule) == before.owners.get(&granule),
                        "schedule prefix {prefix:?} should not steal ownership on failed write conflict"
                    );
                }
                if step.error_kind == Some(LockModelErrorKind::WriteVersionMismatch) {
                    ensure!(
                        before.read_versions.get(&(tx, granule))
                            == after.read_versions.get(&(tx, granule)),
                        "schedule prefix {prefix:?} should preserve the original read version on a stale write"
                    );
                    ensure!(
                        after.owners == before.owners,
                        "schedule prefix {prefix:?} should preserve ownership on a stale write"
                    );
                }
            }
        }

        Ok(())
    }

    fn run_lock_model_schedule(schedule: &[LockModelOp]) -> Result<LockModelState> {
        let mut locks = LockBased::default();
        let mut model = LockModelState::default();
        let mut prefix = Vec::with_capacity(schedule.len());

        let actual_initial = snapshot_lock_state(&locks.snapshot_for_test())?;
        ensure!(
            actual_initial == model,
            "initial lock state diverged before running any schedule"
        );

        for &op in schedule {
            prefix.push(op);
            let before = model.clone();
            let step = model.apply(op);
            let actual_error = apply_lock_model_op(&mut locks, op);
            let actual = snapshot_lock_state(&locks.snapshot_for_test())?;
            model.assert_internal_invariants()?;
            ensure!(
                actual == model,
                "schedule prefix {prefix:?} diverged\nexpected: {model:?}\nactual:   {actual:?}"
            );
            assert_lock_step(&prefix, op, &before, &model, step, actual_error)?;
        }

        Ok(model)
    }

    fn exhaustive_lock_model_alphabet() -> Vec<LockModelOp> {
        let mut ops = Vec::new();
        for tx in [1, 2] {
            for granule in [0, 1] {
                for version in [0, 1] {
                    ops.push(LockModelOp::Read {
                        tx,
                        granule,
                        version,
                    });
                    ops.push(LockModelOp::Write {
                        tx,
                        granule,
                        version,
                    });
                }
            }
            ops.push(LockModelOp::Abort { tx });
            ops.push(LockModelOp::Release { tx });
        }
        ops
    }

    fn run_exhaustive_lock_model_schedules(max_len: usize) -> Result<usize> {
        fn visit(
            prefix: &mut Vec<LockModelOp>,
            real: &LockBased,
            model: &LockModelState,
            alphabet: &[LockModelOp],
            remaining: usize,
        ) -> Result<usize> {
            let mut schedule_count = 1;
            if remaining == 0 {
                return Ok(schedule_count);
            }

            for &op in alphabet {
                prefix.push(op);
                let mut next_real = real.clone_for_test();
                let mut next_model = model.clone();
                let step = next_model.apply(op);
                let actual_error = apply_lock_model_op(&mut next_real, op);
                let actual = snapshot_lock_state(&next_real.snapshot_for_test())?;
                next_model.assert_internal_invariants()?;
                ensure!(
                    actual == next_model,
                    "schedule prefix {prefix:?} diverged\nexpected: {next_model:?}\nactual:   {actual:?}"
                );
                let before = model.clone();
                assert_lock_step(prefix, op, &before, &next_model, step, actual_error)?;
                schedule_count += visit(prefix, &next_real, &next_model, alphabet, remaining - 1)?;
                prefix.pop();
            }

            Ok(schedule_count)
        }

        let alphabet = exhaustive_lock_model_alphabet();
        let mut prefix = Vec::new();
        let real = LockBased::default();
        let model = LockModelState::default();
        visit(&mut prefix, &real, &model, &alphabet, max_len)
    }

    fn lock_model_op_strategy() -> impl Strategy<Value = LockModelOp> {
        prop_oneof![
            (1u64..=2, 0u8..=1, 0u64..=1).prop_map(|(tx, granule, version)| {
                LockModelOp::Read {
                    tx,
                    granule,
                    version,
                }
            }),
            (1u64..=2, 0u8..=1, 0u64..=1).prop_map(|(tx, granule, version)| {
                LockModelOp::Write {
                    tx,
                    granule,
                    version,
                }
            }),
            (1u64..=2).prop_map(|tx| LockModelOp::Abort { tx }),
            (1u64..=2).prop_map(|tx| LockModelOp::Release { tx }),
        ]
    }

    #[test]
    fn model_lock_based_deterministic_schedule_matches_reference_world() {
        let schedule = vec![
            LockModelOp::Write {
                tx: 2,
                granule: 0,
                version: 0,
            },
            LockModelOp::Read {
                tx: 1,
                granule: 0,
                version: 0,
            },
            LockModelOp::Write {
                tx: 1,
                granule: 0,
                version: 0,
            },
            LockModelOp::Write {
                tx: 1,
                granule: 1,
                version: 1,
            },
            LockModelOp::Release { tx: 1 },
        ];

        let outcome = run_lock_model_schedule(&schedule).unwrap();

        assert!(outcome.owners.is_empty());
        assert!(outcome.owner_sets.is_empty());
        assert!(outcome.read_versions.is_empty());
    }

    #[test]
    fn model_lock_based_exhaustive_small_schedules_match_reference_world() {
        // Default runs stay quick by covering the full alphabet through length 3.
        // Opt in to the full depth-5 enumeration when explicitly requested.
        let full_exhaustive =
            std::env::var(MODEL_LOCK_BASED_EXHAUSTIVE_ENV).is_ok_and(|value| value == "1");
        let (max_len, expected_schedule_count) = if full_exhaustive {
            (
                MODEL_LOCK_BASED_FULL_MAX_EXHAUSTIVE_LEN,
                MODEL_LOCK_BASED_FULL_EXHAUSTIVE_SCHEDULES,
            )
        } else {
            (
                MODEL_LOCK_BASED_DEFAULT_MAX_EXHAUSTIVE_LEN,
                MODEL_LOCK_BASED_DEFAULT_EXHAUSTIVE_SCHEDULES,
            )
        };

        let schedule_count = run_exhaustive_lock_model_schedules(max_len).unwrap();

        assert_eq!(schedule_count, expected_schedule_count);
    }

    #[test]
    fn model_lock_based_generated_schedules_match_reference_world() {
        // Exhaustive coverage already owns the tiny prefix space. These fixed-seed
        // profiles spend the same budget on longer churn histories instead.
        for (cases, seed, len_range) in [
            (64, 0x5eed_0005, 4..=12usize),
            (32, 0x5eed_0505, 24..=48usize),
        ] {
            let mut runner = TestRunner::new(Config {
                cases,
                failure_persistence: None,
                max_shrink_iters: 256,
                rng_seed: RngSeed::Fixed(seed),
                ..Config::default()
            });

            runner
                .run(
                    &prop::collection::vec(lock_model_op_strategy(), len_range),
                    |schedule| {
                        run_lock_model_schedule(&schedule)
                            .map_err(|error| TestCaseError::fail(error.to_string()))?;
                        Ok(())
                    },
                )
                .unwrap();
        }
    }
}

#[test]
fn transaction_local_read_permission_survives_materialization() {
    assert_local_permission_survives_materialization(false);
}

#[test]
fn transaction_local_write_permission_without_mutation_survives_materialization() {
    assert_local_permission_survives_materialization(true);
}

#[test]
fn transaction_local_materialization_remaps_cycles_and_preserves_conflicts() {
    clear_current_thread_transaction_for_test();
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();
    let owner = TransactionId::from_raw(1);
    let contender = TransactionId::from_raw(100_001);

    state.enter_transaction(owner).unwrap();
    let left = state
        .allocate_transaction_local_struct(vec![ObjectValue::Ref(None)], None)
        .unwrap();
    let right = state
        .allocate_transaction_local_struct(vec![ObjectValue::Ref(Some(left))], None)
        .unwrap();
    state
        .stage_struct_field(&mut objects, left, 0, ObjectValue::Ref(Some(right)))
        .unwrap();
    let left_handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, left, |_| false)
        .unwrap();
    let right_handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, right, |_| false)
        .unwrap();

    state
        .materialize_transaction_local_objects_for_workspace_switch(&mut objects)
        .unwrap();
    let shared_left = objects
        .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(left_handle))
        .unwrap();
    let shared_right = objects
        .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(right_handle))
        .unwrap();
    assert_eq!(
        state
            .read_struct_field(&mut objects, shared_left, 0)
            .unwrap(),
        ObjectValue::Ref(Some(shared_right))
    );

    state.restore_transaction(None).unwrap();
    state.enter_transaction(contender).unwrap();
    let error = state
        .acquire_tref_read_for_transaction_ref_handle(&mut objects, left_handle)
        .unwrap_err();
    assert!(
        error.to_string().contains("transaction read conflict"),
        "{error:?}"
    );
    state.abort().unwrap();

    state.restore_transaction(Some(owner)).unwrap();
    assert!(state.commit_object_payloads(&mut objects).unwrap());
    state.complete_commit().unwrap();

    state.begin().unwrap();
    assert!(
        state
            .acquire_tref_read_for_transaction_ref_handle(&mut objects, left_handle)
            .unwrap()
    );
    assert!(
        state
            .acquire_tref_read_for_transaction_ref_handle(&mut objects, right_handle)
            .unwrap()
    );
    assert_eq!(
        state
            .read_object_payload(&mut objects, shared_left)
            .unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::Ref(Some(shared_right))])
    );
    assert_eq!(
        state
            .read_object_payload(&mut objects, shared_right)
            .unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::Ref(Some(shared_left))])
    );
    state.abort().unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn transaction_local_materialization_allows_older_contender_to_wound_owner() {
    clear_current_thread_transaction_for_test();
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();
    let owner = TransactionId::from_raw(2);
    let contender = TransactionId::from_raw(1);

    state.enter_transaction(owner).unwrap();
    let local = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(7)], None)
        .unwrap();
    state
        .stage_struct_field(&mut objects, local, 0, ObjectValue::I32(9))
        .unwrap();
    let handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, local, |_| false)
        .unwrap();
    state
        .materialize_transaction_local_objects_for_workspace_switch(&mut objects)
        .unwrap();
    state.restore_transaction(None).unwrap();

    state.enter_transaction(contender).unwrap();
    assert!(
        state
            .acquire_tref_read_for_transaction_ref_handle(&mut objects, handle)
            .unwrap()
    );
    assert!(
        !state.transaction_is_open(owner),
        "the older contender must remove the younger materialized owner"
    );
    state.abort_allocated_objects(&mut objects).unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn transaction_volatile_materialization_isolated_across_object_tables() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::default();
    let mut first_objects = ObjectTable::default();
    first_objects.set_shared_region_runtime(Some(runtime.clone()));
    let mut second_objects = ObjectTable::default();
    second_objects.set_shared_region_runtime(Some(runtime.clone()));
    let mut first = TransactionState::default();
    first.set_shared_region_runtime(Some(runtime.clone()));
    let mut second = TransactionState::default();
    second.set_shared_region_runtime(Some(runtime));

    let first_tid = TransactionId::from_raw(1);
    first.enter_transaction(first_tid).unwrap();
    let first_local = first
        .allocate_transaction_local_struct(vec![ObjectValue::I32(1)], None)
        .unwrap();
    first
        .stage_struct_field(&mut first_objects, first_local, 0, ObjectValue::I32(11))
        .unwrap();
    first
        .materialize_transaction_local_objects_for_workspace_switch(&mut first_objects)
        .unwrap();
    first.restore_transaction(None).unwrap();

    let second_tid = TransactionId::from_raw(2);
    second.enter_transaction(second_tid).unwrap();
    let second_local = second
        .allocate_transaction_local_struct(vec![ObjectValue::I32(2)], None)
        .unwrap();
    second
        .stage_struct_field(&mut second_objects, second_local, 0, ObjectValue::I32(22))
        .unwrap();
    second
        .materialize_transaction_local_objects_for_workspace_switch(&mut second_objects)
        .expect("unrelated store-local object zero must have a distinct volatile granule");

    assert_eq!(first_objects.live_count(), 1);
    assert_eq!(second_objects.live_count(), 1);
    second.abort_allocated_objects(&mut second_objects).unwrap();
    first.restore_transaction(Some(first_tid)).unwrap();
    first.abort_allocated_objects(&mut first_objects).unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn transaction_materialization_rolls_back_association_after_acquisition_failure() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::default();
    let runtime_control = runtime.clone();
    let mut owner_objects = ObjectTable::default();
    owner_objects.set_shared_region_runtime(Some(runtime.clone()));
    let mut contender_objects = ObjectTable::default();
    contender_objects.set_shared_region_runtime(Some(runtime.clone()));
    let mut owner = TransactionState::default();
    owner.set_shared_region_runtime(Some(runtime.clone()));
    let mut contender = TransactionState::default();
    contender.set_shared_region_runtime(Some(runtime));

    let owner_tid = TransactionId::from_raw(1);
    owner.enter_transaction(owner_tid).unwrap();
    let owner_local = owner
        .allocate_transaction_local_struct(vec![ObjectValue::I32(1)], None)
        .unwrap();
    owner
        .stage_struct_field(&mut owner_objects, owner_local, 0, ObjectValue::I32(11))
        .unwrap();
    owner
        .materialize_transaction_local_objects_for_workspace_switch(&mut owner_objects)
        .unwrap();
    owner.restore_transaction(None).unwrap();
    runtime_control
        .acquire_granule_write(
            owner_tid,
            GranuleId::Object {
                object_id: ObjectId { object_index: 1 },
            },
            0,
        )
        .unwrap();

    contender
        .enter_transaction(TransactionId::from_raw(2))
        .unwrap();
    let contender_local = contender
        .allocate_transaction_local_struct(vec![ObjectValue::I32(2)], None)
        .unwrap();
    let contender_handle = contender
        .transaction_ref_handle_for_object_id_avoiding(
            &mut contender_objects,
            contender_local,
            |_| false,
        )
        .unwrap();
    contender
        .stage_struct_field(
            &mut contender_objects,
            contender_local,
            0,
            ObjectValue::I32(22),
        )
        .unwrap();

    let error = contender
        .materialize_transaction_local_objects_for_workspace_switch(&mut contender_objects)
        .unwrap_err();
    assert!(error.to_string().contains("transaction write conflict"));
    assert_eq!(contender_objects.live_count(), 0);
    assert_eq!(
        contender_objects.known_object_id_for_transaction_ref_handle(
            native_volatile_handle_for_test(contender_handle)
        ),
        None,
        "failed materialization must remove its raw-handle association"
    );

    runtime_control
        .release_transaction_for_test(owner_tid)
        .unwrap();
    contender
        .materialize_transaction_local_objects_for_workspace_switch(&mut contender_objects)
        .expect("materialization must be retryable after its conflicting owner exits");
    assert!(
        contender_objects
            .known_object_id_for_transaction_ref_handle(native_volatile_handle_for_test(
                contender_handle
            ))
            .is_some()
    );
    contender
        .abort_allocated_objects(&mut contender_objects)
        .unwrap();
    owner
        .abort_transaction_allocated_objects(&mut owner_objects, owner_tid)
        .unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn lock_based_allows_shared_reads_and_writer_upgrade() {
    let mut locks = LockBased::default();
    let first = TransactionId::from_raw(1);
    let second = TransactionId::from_raw(2);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    locks.record_read_for_test(first, granule, 5).unwrap();
    locks.record_read_for_test(second, granule, 5).unwrap();
    locks.acquire_write_for_test(second, granule, 5).unwrap();
}

#[test]
fn lock_based_writer_excludes_other_transactions() {
    let mut locks = LockBased::default();
    let first = TransactionId::from_raw(1);
    let second = TransactionId::from_raw(2);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    locks.acquire_write_for_test(first, granule, 3).unwrap();

    let read_error = locks
        .record_read_result_for_test(second, granule, 3)
        .unwrap_err();
    assert_eq!(read_error, LockBasedConflictKindForTest::ReadOwnedByOther);

    let write_error = locks
        .acquire_write_result_for_test(second, granule, 3)
        .unwrap_err();
    assert_eq!(write_error, LockBasedConflictKindForTest::WriteOwnedByOther);
}

#[test]
fn lock_based_conflicts_are_released_on_abort() {
    let mut locks = LockBased::default();
    let first = TransactionId(1);
    let second = TransactionId(2);

    locks.acquire_memory_granule_write(first, 0, 0).unwrap();
    assert!(locks.acquire_memory_granule_read(second, 0, 0).is_err());

    locks.release_transaction(first);

    locks.acquire_memory_granule_read(second, 0, 0).unwrap();
}

#[test]
fn lock_based_supports_upgrade_and_release() {
    let mut locks = LockBased::default();
    let first = TransactionId(1);
    let second = TransactionId(2);

    locks.acquire_memory_granule_read(first, 0, 7).unwrap();
    locks.acquire_memory_granule_write(first, 0, 7).unwrap();
    locks.release_transaction(first);

    locks.acquire_memory_granule_write(second, 0, 7).unwrap();
}

#[test]
fn lock_based_write_conflict_aborts_current_transaction() {
    let mut locks = LockBased::default();
    let first = TransactionId::from_raw(1);
    let second = TransactionId::from_raw(2);
    let conflicted = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 0,
    };
    let independent = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 1,
    };

    locks.acquire_write_for_test(first, conflicted, 9).unwrap();
    locks
        .acquire_write_for_test(second, independent, 3)
        .unwrap();

    let error = locks
        .acquire_write_result_for_test(second, conflicted, 9)
        .unwrap_err();
    assert_eq!(error, LockBasedConflictKindForTest::WriteOwnedByOther);
    assert_eq!(locks.owner_for_test(independent), Some(second));

    locks.abort_for_test(second);

    assert_eq!(locks.owner_for_test(conflicted), Some(first));
    assert_eq!(locks.owner_for_test(independent), None);
}

#[test]
fn lock_based_validates_optimistic_reads_at_commit() {
    let mut locks = LockBased::default();
    let reader = TransactionId::from_raw(1);
    let writer = TransactionId::from_raw(2);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 0,
    };

    locks.record_read_for_test(reader, granule, 7).unwrap();
    locks.acquire_write_for_test(writer, granule, 7).unwrap();
    locks.abort_for_test(writer);

    let error = locks
        .validate_read_result_for_test(reader, granule, 8)
        .unwrap_err();
    assert_eq!(error, LockBasedConflictKindForTest::ReadVersionMismatch);
}

#[test]
fn lock_based_stale_read_does_not_release_another_writer() {
    let mut locks = LockBased::default();
    let older = TransactionId::from_raw(1);
    let younger = TransactionId::from_raw(2);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 0,
    };

    locks.record_read_for_test(older, granule, 7).unwrap();
    locks.acquire_write_for_test(younger, granule, 7).unwrap();

    let error = locks
        .record_read_result_for_test(older, granule, 8)
        .unwrap_err();
    assert_eq!(error, LockBasedConflictKindForTest::ReadVersionMismatch);
    assert_eq!(locks.owner_for_test(granule), Some(younger));
}

#[test]
fn lock_based_stale_write_does_not_release_another_writer() {
    let mut locks = LockBased::default();
    let older = TransactionId::from_raw(1);
    let younger = TransactionId::from_raw(2);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 0,
    };

    locks.record_read_for_test(older, granule, 7).unwrap();
    locks.acquire_write_for_test(younger, granule, 7).unwrap();

    let error = locks
        .acquire_write_result_for_test(older, granule, 8)
        .unwrap_err();
    assert_eq!(error, LockBasedConflictKindForTest::WriteVersionMismatch);
    assert_eq!(locks.owner_for_test(granule), Some(younger));
}

#[test]
fn lock_based_abort_releases_owned_granules() {
    let mut locks = LockBased::default();
    let transaction = TransactionId::from_raw(1);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 0,
    };

    locks
        .acquire_write_for_test(transaction, granule, 4)
        .unwrap();
    assert_eq!(locks.owner_for_test(granule), Some(transaction));

    locks.abort_for_test(transaction);

    assert_eq!(locks.owner_for_test(granule), None);
}
