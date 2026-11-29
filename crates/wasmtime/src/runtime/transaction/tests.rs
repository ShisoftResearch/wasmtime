macro_rules! transaction_global_test {
    ($(#[$attribute:meta])* fn $name:ident($compile:ident) $body:block) => {
        $(#[$attribute])*
        fn $name(persistent: bool) {
            let $compile = |engine: &crate::Engine, source: &str| {
                if persistent {
                    self::transaction_test_module(engine, &source.replace("(tglobal ", "(pglobal "))
                } else {
                    self::transaction_test_module(engine, source)
                }
            };
            $body
        }

        $(#[$attribute])*
        mod $name {
            #[test]
            fn tglobal() {
                super::$name(false);
            }

            #[test]
            fn pglobal() {
                super::$name(true);
            }
        }
    };
}
use super::config::TMemoryRegionConfig;
use super::*;
use crate::AsContextMut;
use crate::runtime::store::AsStoreOpaque;
use alloc::sync::Arc;
use wasmtime_environ::TransactionRefBits;

// ObjectTable's allocator owns native volatile handles; the selected ABI wraps
// those handles explicitly, while persistent references resolve through State.
fn transaction_volatile_ref_for_test(handle: u32) -> TransactionRefBits {
    SelectedAddressing::encode_volatile(handle).unwrap().bits()
}

fn native_volatile_handle_for_test(raw: TransactionRefBits) -> u32 {
    match SelectedAddressing::classify_ref(SelectedRef::from_bits(raw)).unwrap() {
        RefClass::Volatile(handle) => handle,
        other => panic!("expected a volatile reference fixture, got {other:?}"),
    }
}

#[test]
fn typed_snapshot_roots_share_object_identity_with_wide_externalized_inner() {
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    state.begin().unwrap();
    let local = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(17)], None)
        .unwrap();
    let raw = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, local, |_| false)
        .unwrap();
    #[cfg(feature = "transaction-address-offset")]
    assert!(raw > u64::from(u32::MAX));
    state.stage_global(0, GlobalSnapshot::TxnRef(raw)).unwrap();
    state
        .stage_global(
            1,
            GlobalSnapshot::ExternalizedRef {
                wrapper: 0x1234,
                inner: raw,
            },
        )
        .unwrap();
    state
        .stage_table_element_owned(None, 0, 0, TableElementSnapshot::TxnRef(raw))
        .unwrap();
    state
        .promote_persistent_references_before_commit(&mut objects)
        .unwrap();
    let promoted = state.promoted_object_for_test(local).unwrap();
    let delta = state.staged_persistent_root_delta(&objects).unwrap();
    assert_eq!(delta.roots.len(), 3);
    assert!(
        delta
            .roots
            .values()
            .all(|roots| *roots == object_set([promoted]))
    );
    let gc_delta = state.persistent_gc_commit_delta(&objects, &[]).unwrap();
    assert_eq!(gc_delta.new_roots, object_set([promoted]));
    state.abort_allocated_objects(&mut objects).unwrap();
}

#[test]
fn transaction_gc_host_roots_deduplicate_and_expire_without_resurrection() {
    let mut roots = crate::RootSet::default();
    let outer_scope = roots.enter_lifo_scope();
    let outer = roots.push_transaction_root(500);
    let inner_scope = roots.enter_lifo_scope();
    for _round in 0..10_000 {
        assert_eq!(roots.push_transaction_root(500), outer);
    }
    assert_eq!(roots.enter_lifo_scope(), inner_scope);
    let inner = roots.push_transaction_root(502);
    roots.exit_lifo_scope(None, inner_scope);
    assert_eq!(roots.transaction_root_handle(outer), Some(500));
    assert_eq!(roots.transaction_root_handle(inner), None);
    let replacement = roots.push_transaction_root(502);
    assert_ne!(replacement, inner);
    roots.exit_lifo_scope(None, outer_scope);
    assert!(roots.transaction_root_handles().is_empty());
    let (owned, alive) = roots.push_owned_transaction_root(504);
    let alias = alive.clone();
    drop(alive);
    assert_eq!(roots.transaction_root_handles(), vec![504]);
    drop(alias);
    assert_eq!(roots.transaction_root_handle(owned), None);
    assert!(roots.transaction_root_handles().is_empty());
    for _round in 0..1000 {
        let (_, alive) = roots.push_owned_transaction_root(504);
        drop(alive);
        assert!(roots.transaction_root_handles().is_empty());
    }
}

#[test]
fn transaction_gc_dangling_graph_rejects_before_sweeping_or_compacting() {
    let mut objects = ObjectTable::default();
    let missing = ObjectId { object_index: 500 };
    let parent = objects
        .allocate_struct(vec![ObjectValue::Ref(Some(missing))])
        .unwrap();
    let orphan = objects.allocate_struct(vec![ObjectValue::I32(42)]).unwrap();
    let parent_handle = objects
        .transaction_ref_handle_for_object_id(parent)
        .unwrap();
    let before_records = objects.heap.record_count();
    let before_capacity = objects.heap.volatile_capacity_bytes();
    assert!(objects.collect_volatile_objects([parent]).is_err());
    assert!(objects.collect_volatile_objects([missing]).is_err());
    assert_eq!(objects.live_count(), 2);
    assert_eq!(objects.heap.record_count(), before_records);
    assert_eq!(objects.heap.volatile_capacity_bytes(), before_capacity);
    assert_eq!(
        objects
            .object_id_for_transaction_ref_handle(parent_handle)
            .unwrap(),
        parent
    );
    assert_eq!(
        objects.payload(orphan).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(42)])
    );
}

#[test]
fn transaction_gc_tombstones_are_compact_and_prevent_handle_aba() {
    let mut objects = ObjectTable::default();
    let mut first_handle = None;
    let mut last_handle = 0;
    for value in 0..1000 {
        let object = objects
            .allocate_struct(vec![ObjectValue::I32(value)])
            .unwrap();
        last_handle = objects
            .transaction_ref_handle_for_object_id(object)
            .unwrap();
        first_handle.get_or_insert(last_handle);
        let report = objects.collect_volatile_objects([]).unwrap();
        assert_eq!(report.retired_handle_ranges, 1);
        assert_eq!(report.volatile_capacity_bytes, 0);
        assert!(objects.reserved_transaction_ref_handles.is_empty());
        assert!(
            objects
                .object_id_for_transaction_ref_handle(first_handle.unwrap())
                .is_err()
        );
    }
    objects.next_transaction_ref_handle = first_handle.unwrap();
    assert_eq!(
        objects
            .reserve_transaction_ref_handle_avoiding(|_| false)
            .unwrap(),
        last_handle + 2
    );
}

#[test]
fn transaction_gc_active_and_suspended_work_are_not_swept() {
    clear_current_thread_transaction_for_test();
    let mut objects = ObjectTable::default();
    objects.allocate_struct(vec![ObjectValue::I32(42)]).unwrap();
    let mut state = TransactionState::default();
    let transaction = state.begin().unwrap();
    assert!(!state.can_collect_volatile_objects());
    assert!(state.collect_volatile_objects(&mut objects, &[]).is_err());
    state.restore_transaction(None).unwrap();
    assert!(!state.can_collect_volatile_objects());
    assert!(state.collect_volatile_objects(&mut objects, &[]).is_err());
    assert_eq!(objects.live_count(), 1);
    state.restore_transaction(Some(transaction)).unwrap();
    state.abort().unwrap();
    assert_eq!(
        state
            .collect_volatile_objects(&mut objects, &[])
            .unwrap()
            .reclaimed_objects,
        1
    );
}

#[test]
fn transaction_tail_start_joins_without_stealing_or_leaving_pending_ownership() {
    let mut state = TransactionState::default();
    let region = TransactionRegionRuntime::default();
    state.request_tfunc_tail_start().unwrap();
    assert!(state.claim_tfunc_tail_for_host(&region).unwrap());
    let owner = state.active_transaction().unwrap();
    state.request_tfunc_tail_start().unwrap();
    assert!(!state.claim_tfunc_tail_for_host(&region).unwrap());
    assert_eq!(state.active_transaction(), Some(owner));
    assert!(!state.take_active_tfunc_ownership());
    state.transfer_active_tfunc_ownership().unwrap();
    assert!(state.request_tfunc_tail_start().is_err());
    assert!(state.take_active_tfunc_ownership());
    assert!(!state.take_active_tfunc_ownership());
    state
        .abort_allocated_objects(&mut ObjectTable::default())
        .unwrap();
    assert_eq!(state.active_transaction(), None);
}

#[test]
fn recovered_global_slots_cannot_be_silently_initialized_again() {
    let owner = InstanceId::from_u32(0);
    let logical_id = ((PackedGranuleDomain::TGlobal as u64) << 60)
        | pack_persistent_global_root_index(Some(owner.as_u32()), 3).unwrap();
    for shared in [false, true] {
        let mut state = TransactionState::default();
        if shared {
            state.shared_region_runtime = Some(TransactionRegionRuntime::default());
        }
        state
            .install_recovered_persistent_root_state([], [(logical_id, 1)])
            .unwrap();
        assert!(state.ensure_global_recovery_bound(owner, 3).is_err());
        assert!(state.ensure_global_recovery_bound(owner, 4).is_ok());
        assert!(
            state
                .ensure_global_recovery_bound(InstanceId::from_u32(1), 3)
                .is_ok()
        );
        if let Some(runtime) = state.shared_region_runtime.clone() {
            let mut another_store = TransactionState::default();
            another_store.set_shared_region_runtime(Some(runtime));
            assert!(
                another_store
                    .ensure_global_recovery_bound(owner, 3)
                    .is_err()
            );
        }
    }
}

#[test]
fn mvcc_gc_policy_default_is_current_state_only_and_object_safe() {
    let policy = CurrentStatePersistentGc::default();
    let policy: &dyn TransactionPersistentGc = &policy;

    assert_eq!(policy.mvcc_mode(), GcMvccMode::CurrentStateOnly);
}

#[test]
fn mvcc_gc_policy_identity_is_independent_of_backend_and_compiled_cc_configuration() {
    let state = TransactionState::default();
    let policy_identity = state.persistent_gc_policy_identity_for_test();
    let configurations = [
        TransactionConfig::with_tmemory_backend(TMemoryBackend::VMemory).unwrap(),
        TransactionConfig::with_file_backed_tmemory_temp().unwrap(),
        TransactionConfig::with_tmemory_backend(TMemoryBackend::DaxPmem).unwrap(),
    ];

    assert_eq!(
        configurations
            .iter()
            .map(TransactionConfig::tmemory_backend)
            .collect::<Vec<_>>(),
        vec![
            TMemoryBackend::VMemory,
            TMemoryBackend::FileBackedMemory,
            TMemoryBackend::DaxPmem,
        ]
    );
    for configuration in configurations {
        assert_eq!(
            configuration.concurrency_control(),
            TransactionConcurrencyPolicy::default_for_build()
        );
        drop(TMemory::new(configuration, 1, Some(1)).unwrap());
        assert_eq!(
            state.persistent_gc_policy_identity_for_test(),
            policy_identity
        );
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MvccGcPolicyCall {
    MarkSweep,
    Maintenance,
    FinishSweep,
    Compaction,
}

struct RecordingPersistentGc {
    mode: GcMvccMode,
    panic_on_mvcc_mode_query: bool,
    calls: Arc<std::sync::Mutex<Vec<MvccGcPolicyCall>>>,
    hook: Option<Arc<PersistentGcPolicyTestHook>>,
}

type PersistentGcPolicyTestHook = dyn Fn(
        MvccGcPolicyCall,
        Option<&MvccGcMetadata>,
        &mut TransactionState,
        &mut ObjectTable,
    ) -> Result<()>
    + Send
    + Sync;

impl core::fmt::Debug for RecordingPersistentGc {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RecordingPersistentGc")
            .field("mode", &self.mode)
            .field("panic_on_mvcc_mode_query", &self.panic_on_mvcc_mode_query)
            .finish_non_exhaustive()
    }
}

impl RecordingPersistentGc {
    fn new(
        mode: GcMvccMode,
    ) -> (
        Arc<dyn TransactionPersistentGc>,
        Arc<std::sync::Mutex<Vec<MvccGcPolicyCall>>>,
    ) {
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        (
            Arc::new(Self {
                mode,
                panic_on_mvcc_mode_query: false,
                calls: calls.clone(),
                hook: None,
            }),
            calls,
        )
    }

    fn with_hook(
        mode: GcMvccMode,
        hook: Arc<PersistentGcPolicyTestHook>,
    ) -> (
        Arc<dyn TransactionPersistentGc>,
        Arc<std::sync::Mutex<Vec<MvccGcPolicyCall>>>,
    ) {
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        (
            Arc::new(Self {
                mode,
                panic_on_mvcc_mode_query: false,
                calls: calls.clone(),
                hook: Some(hook),
            }),
            calls,
        )
    }

    fn record(
        &self,
        call: MvccGcPolicyCall,
        mvcc: Option<&MvccGcMetadata>,
        state: &mut TransactionState,
        objects: &mut ObjectTable,
    ) -> Result<()> {
        self.calls.lock().unwrap().push(call);
        match &self.hook {
            Some(hook) => hook(call, mvcc, state, objects),
            None => Ok(()),
        }
    }
}

impl TransactionPersistentGc for RecordingPersistentGc {
    fn mvcc_mode(&self) -> GcMvccMode {
        assert!(
            !self.panic_on_mvcc_mode_query,
            "non-MVCC dispatch must not query the policy MVCC mode"
        );
        self.mode
    }

    fn persistent_mark_sweep_collect(
        &self,
        _mvcc: Option<&MvccGcMetadata>,
        _state: &mut TransactionState,
        _objects: &mut ObjectTable,
    ) -> Result<PersistentMarkSweepReport> {
        self.record(MvccGcPolicyCall::MarkSweep, _mvcc, _state, _objects)?;
        Ok(PersistentMarkSweepReport::default())
    }

    fn persistent_gc_maintenance_step(
        &self,
        _mvcc: Option<&MvccGcMetadata>,
        _state: &mut TransactionState,
        _objects: &mut ObjectTable,
        _budget: PersistentGcBudget,
    ) -> Result<PersistentGcStepReport> {
        self.record(MvccGcPolicyCall::Maintenance, _mvcc, _state, _objects)?;
        Ok(PersistentGcStepReport::default())
    }

    fn finish_persistent_gc_cycle_and_sweep(
        &self,
        _mvcc: Option<&MvccGcMetadata>,
        _state: &mut TransactionState,
        _objects: &mut ObjectTable,
    ) -> Result<Option<PersistentMarkSweepReport>> {
        self.record(MvccGcPolicyCall::FinishSweep, _mvcc, _state, _objects)?;
        Ok(None)
    }

    fn compact_persistent_object_chunks(
        &self,
        _mvcc: Option<&MvccGcMetadata>,
        _state: &mut TransactionState,
        _objects: &mut ObjectTable,
        _recovery_report: &PersistentRecoveryGcReport,
        _permit: Option<&super::region_runtime::PersistentGcRegionPermit>,
    ) -> Result<PersistentObjectCompactionReport> {
        self.record(MvccGcPolicyCall::Compaction, _mvcc, _state, _objects)?;
        Ok(PersistentObjectCompactionReport::default())
    }
}

fn invoke_persistent_gc_policy_entry(
    call: MvccGcPolicyCall,
    state: &mut TransactionState,
    objects: &mut ObjectTable,
) -> Result<()> {
    match call {
        MvccGcPolicyCall::MarkSweep => state
            .persistent_mark_sweep_collect_for_test(objects)
            .map(|_| ()),
        MvccGcPolicyCall::Maintenance => state
            .persistent_gc_maintenance_step_for_test(objects, PersistentGcBudget::objects(1))
            .map(|_| ()),
        MvccGcPolicyCall::FinishSweep => state
            .finish_persistent_gc_cycle_and_sweep_for_test(objects)
            .map(|_| ()),
        MvccGcPolicyCall::Compaction => state
            .compact_persistent_object_chunks_for_test(
                objects,
                &PersistentRecoveryGcReport::default(),
            )
            .map(|_| ()),
    }
}

fn invoke_all_persistent_gc_policy_entries(
    state: &mut TransactionState,
    objects: &mut ObjectTable,
) {
    for call in all_persistent_gc_policy_calls() {
        invoke_persistent_gc_policy_entry(call, state, objects).unwrap();
    }
}

fn all_persistent_gc_policy_calls() -> Vec<MvccGcPolicyCall> {
    vec![
        MvccGcPolicyCall::MarkSweep,
        MvccGcPolicyCall::Maintenance,
        MvccGcPolicyCall::FinishSweep,
        #[cfg(not(feature = "transaction-address-offset"))]
        MvccGcPolicyCall::Compaction,
    ]
}

#[test]
fn mvcc_gc_policy_local_dispatches_all_supported_entries() {
    let (policy, calls) = RecordingPersistentGc::new(GcMvccMode::CurrentStateOnly);
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    state.set_persistent_gc_policy_for_test(policy);

    invoke_all_persistent_gc_policy_entries(&mut state, &mut objects);

    assert_eq!(*calls.lock().unwrap(), all_persistent_gc_policy_calls());
}

#[test]
fn mvcc_gc_policy_shared_dispatches_all_supported_entries() {
    let (local_policy, local_calls) = RecordingPersistentGc::new(GcMvccMode::CurrentStateOnly);
    let (shared_policy, shared_calls) = RecordingPersistentGc::new(GcMvccMode::CurrentStateOnly);
    let runtime = TransactionRegionRuntime::default();
    runtime
        .set_persistent_gc_policy_for_test(shared_policy)
        .unwrap();
    let mut state = TransactionState::default();
    state.set_persistent_gc_policy_for_test(local_policy);
    state.set_shared_region_runtime(Some(runtime));
    let mut objects = ObjectTable::default();

    invoke_all_persistent_gc_policy_entries(&mut state, &mut objects);

    assert!(local_calls.lock().unwrap().is_empty());
    assert_eq!(
        *shared_calls.lock().unwrap(),
        all_persistent_gc_policy_calls()
    );
}

#[test]
fn mvcc_gc_policy_active_and_suspended_work_reject_before_callback() {
    clear_current_thread_transaction_for_test();
    let (active_policy, active_calls) = RecordingPersistentGc::new(GcMvccMode::CurrentStateOnly);
    let mut active = TransactionState::default();
    active.set_persistent_gc_policy_for_test(active_policy);
    let mut objects = ObjectTable::default();
    active
        .enter_transaction(TransactionId::from_raw(0x6c20))
        .unwrap();
    for call in all_persistent_gc_policy_calls() {
        assert!(invoke_persistent_gc_policy_entry(call, &mut active, &mut objects).is_err());
    }
    assert!(active_calls.lock().unwrap().is_empty());
    active.abort().unwrap();

    let (suspended_policy, suspended_calls) =
        RecordingPersistentGc::new(GcMvccMode::CurrentStateOnly);
    let mut suspended = TransactionState::default();
    suspended.set_persistent_gc_policy_for_test(suspended_policy);
    let transaction = TransactionId::from_raw(0x6c21);
    suspended.enter_transaction(transaction).unwrap();
    suspended.restore_transaction(None).unwrap();
    for call in all_persistent_gc_policy_calls() {
        assert!(invoke_persistent_gc_policy_entry(call, &mut suspended, &mut objects).is_err());
    }
    assert!(suspended_calls.lock().unwrap().is_empty());
    assert!(suspended.abort_transaction(transaction).unwrap());
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_gc_policy_maintenance_error_discards_partially_advanced_state() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x6c30, vec![ObjectValue::I32(1)])
        .unwrap();
    let mut state = TransactionState::default();
    state.install_recovered_persistent_roots([root]).unwrap();
    let (policy, calls) = RecordingPersistentGc::with_hook(
        GcMvccMode::CurrentStateOnly,
        Arc::new(|call, _mvcc, state, objects| {
            assert_eq!(call, MvccGcPolicyCall::Maintenance);
            let step = state.persistent_gc_maintenance_step_uncoordinated(
                objects,
                PersistentGcBudget::objects(1),
            )?;
            assert_eq!(step.scanned_objects, 1);
            assert!(state.persistent_gc_state.is_some());
            Err(crate::format_err!(
                "injected failure after consuming incremental work"
            ))
        }),
    );
    state.set_persistent_gc_policy_for_test(policy);

    let error = state
        .persistent_gc_maintenance_step_for_test(&mut objects, PersistentGcBudget::objects(1))
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "injected failure after consuming incremental work"
    );
    assert_eq!(*calls.lock().unwrap(), vec![MvccGcPolicyCall::Maintenance]);
    assert!(state.persistent_gc_state.is_none());
}

#[test]
fn mvcc_gc_policy_local_replacement_discards_incremental_state() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x6c31, vec![ObjectValue::I32(1)])
        .unwrap();
    let mut state = TransactionState::default();
    state.install_recovered_persistent_roots([root]).unwrap();
    state
        .persistent_gc_maintenance_step_for_test(&mut objects, PersistentGcBudget::objects(1))
        .unwrap();
    assert!(state.persistent_gc_state.is_some());
    let (replacement, _) = RecordingPersistentGc::new(GcMvccMode::CurrentStateOnly);

    state.set_persistent_gc_policy_for_test(replacement);

    assert!(state.persistent_gc_state.is_none());
}

#[test]
fn mvcc_gc_policy_shared_replacement_bumps_epoch_and_restarts_each_store_cycle() {
    let runtime = TransactionRegionRuntime::default();
    let old_epoch = runtime.persistent_gc_epoch().unwrap();
    let mut first = TransactionState::default();
    first.set_shared_region_runtime(Some(runtime.clone()));
    let mut second = TransactionState::default();
    second.set_shared_region_runtime(Some(runtime.clone()));
    let mut first_objects = ObjectTable::default();
    let mut second_objects = ObjectTable::default();
    first
        .persistent_gc_maintenance_step_for_test(&mut first_objects, PersistentGcBudget::objects(1))
        .unwrap();
    second
        .persistent_gc_maintenance_step_for_test(
            &mut second_objects,
            PersistentGcBudget::objects(1),
        )
        .unwrap();
    assert_eq!(
        first.persistent_gc_state.as_ref().unwrap().shared_epoch(),
        Some(old_epoch)
    );
    assert_eq!(
        second.persistent_gc_state.as_ref().unwrap().shared_epoch(),
        Some(old_epoch)
    );

    runtime
        .set_persistent_gc_policy_for_test(Arc::new(CurrentStatePersistentGc))
        .unwrap();
    let new_epoch = runtime.persistent_gc_epoch().unwrap();
    assert_eq!(new_epoch, old_epoch + 1);
    first
        .persistent_gc_maintenance_step_for_test(&mut first_objects, PersistentGcBudget::objects(1))
        .unwrap();
    second
        .persistent_gc_maintenance_step_for_test(
            &mut second_objects,
            PersistentGcBudget::objects(1),
        )
        .unwrap();

    assert_eq!(
        first.persistent_gc_state.as_ref().unwrap().shared_epoch(),
        Some(new_epoch)
    );
    assert_eq!(
        second.persistent_gc_state.as_ref().unwrap().shared_epoch(),
        Some(new_epoch)
    );
}

#[test]
fn mvcc_gc_policy_shared_replacement_cannot_interleave_with_admitted_old_policy() {
    let runtime = TransactionRegionRuntime::default();
    let (callback_entered_tx, callback_entered_rx) = std::sync::mpsc::sync_channel(0);
    let (release_callback_tx, release_callback_rx) = std::sync::mpsc::sync_channel(0);
    let release_callback_rx = Arc::new(std::sync::Mutex::new(release_callback_rx));
    let old_hook_release = release_callback_rx.clone();
    let (old_policy, old_calls) = RecordingPersistentGc::with_hook(
        GcMvccMode::CurrentStateOnly,
        Arc::new(move |call, _mvcc, state, objects| {
            assert_eq!(call, MvccGcPolicyCall::Maintenance);
            callback_entered_tx.send(()).unwrap();
            old_hook_release.lock().unwrap().recv().unwrap();
            state
                .persistent_gc_maintenance_step_uncoordinated(
                    objects,
                    PersistentGcBudget::objects(1),
                )
                .map(|_| ())
        }),
    );
    runtime
        .set_persistent_gc_policy_for_test(old_policy)
        .unwrap();
    let admission_epoch = runtime.persistent_gc_epoch().unwrap();

    let new_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let new_policy = Arc::new(RecordingPersistentGc {
        mode: GcMvccMode::CurrentStateOnly,
        panic_on_mvcc_mode_query: false,
        calls: new_calls.clone(),
        hook: Some(Arc::new(|call, _mvcc, state, objects| {
            assert_eq!(call, MvccGcPolicyCall::Maintenance);
            state
                .persistent_gc_maintenance_step_uncoordinated(
                    objects,
                    PersistentGcBudget::objects(1),
                )
                .map(|_| ())
        })),
    });

    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x6c33, vec![ObjectValue::I32(1)])
        .unwrap();
    let mut state = TransactionState::default();
    state.set_shared_region_runtime(Some(runtime.clone()));
    state.install_recovered_persistent_roots([root]).unwrap();
    let collector = std::thread::spawn(move || {
        let result = state
            .persistent_gc_maintenance_step_for_test(&mut objects, PersistentGcBudget::objects(1));
        (state, objects, result)
    });

    callback_entered_rx.recv().unwrap();
    let replacement_error = runtime
        .set_persistent_gc_policy_for_test(new_policy.clone())
        .unwrap_err();
    assert_eq!(
        replacement_error.to_string(),
        "persistent GC is already active"
    );
    assert_eq!(
        runtime.persistent_gc_epoch().unwrap(),
        admission_epoch,
        "failed replacement must not advance the epoch"
    );
    release_callback_tx.send(()).unwrap();
    let (mut state, mut objects, result) = collector.join().unwrap();
    result.unwrap();
    assert_eq!(
        state.persistent_gc_state.as_ref().unwrap().shared_epoch(),
        Some(admission_epoch)
    );
    assert_eq!(
        *old_calls.lock().unwrap(),
        vec![MvccGcPolicyCall::Maintenance]
    );
    assert!(new_calls.lock().unwrap().is_empty());

    runtime
        .set_persistent_gc_policy_for_test(new_policy)
        .unwrap();
    let replacement_epoch = runtime.persistent_gc_epoch().unwrap();
    assert_eq!(replacement_epoch, admission_epoch + 1);
    state
        .persistent_gc_maintenance_step_for_test(&mut objects, PersistentGcBudget::objects(1))
        .unwrap();

    assert_eq!(
        *new_calls.lock().unwrap(),
        vec![MvccGcPolicyCall::Maintenance]
    );
    assert_eq!(
        state.persistent_gc_state.as_ref().unwrap().shared_epoch(),
        Some(replacement_epoch)
    );
}

#[test]
fn mvcc_gc_policy_shared_replacement_rejects_active_user_commit_without_mutation() {
    let runtime = TransactionRegionRuntime::default();
    let original_epoch = runtime.persistent_gc_epoch().unwrap();
    let user_commit = runtime.begin_user_transaction_region().unwrap();
    let (replacement, replacement_calls) = RecordingPersistentGc::new(GcMvccMode::CurrentStateOnly);

    let error = runtime
        .set_persistent_gc_policy_for_test(replacement.clone())
        .unwrap_err();

    assert_eq!(error.to_string(), "user transaction commit is active");
    assert_eq!(runtime.persistent_gc_epoch().unwrap(), original_epoch);
    drop(user_commit);
    runtime
        .set_persistent_gc_policy_for_test(replacement)
        .unwrap();
    let mut state = TransactionState::default();
    state.set_shared_region_runtime(Some(runtime));
    let mut objects = ObjectTable::default();
    state
        .persistent_mark_sweep_collect_for_test(&mut objects)
        .unwrap();
    assert_eq!(
        *replacement_calls.lock().unwrap(),
        vec![MvccGcPolicyCall::MarkSweep]
    );
}

fn transaction_cc_is_ownerless_multiwriter() -> bool {
    matches!(
        <super::concurrency::SelectedConcurrencyControl as super::concurrency::ConcurrencyControl>::KIND,
        super::TransactionConcurrencyPolicy::OptimisticValidation
    )
        || matches!(
            <super::concurrency::SelectedConcurrencyControl as super::concurrency::ConcurrencyControl>::KIND,
            super::TransactionConcurrencyPolicy::TimestampOrdering
        )
}

fn transaction_cc_read_version_conflict_message() -> &'static str {
    if matches!(
        <super::concurrency::SelectedConcurrencyControl as super::concurrency::ConcurrencyControl>::KIND,
        super::TransactionConcurrencyPolicy::TimestampOrdering
    ) {
        "timestamp ordering read version changed"
    } else {
        "optimistic read version changed"
    }
}

fn transaction_test_module(engine: &crate::Engine, wat: &str) -> crate::Module {
    crate::Module::new(engine, wat::parse_str(wat).unwrap()).unwrap()
}

#[cfg(all(
    not(feature = "transaction-mvcc"),
    not(feature = "transaction-cc-strict-2pl")
))]
fn single_version_certification_assert_runtime_quiescent(runtime: &TransactionRegionRuntime) {
    assert_eq!(
        runtime
            .optimistic_certification_counts_for_test()
            .unwrap()
            .1,
        0
    );
    assert_eq!(runtime.terminal_commit_count_for_test().unwrap(), 0);
}

#[test]
#[cfg(all(unix, has_virtual_memory))]
fn tblock_non_conflict_commit_failure_still_traps() {
    clear_current_thread_transaction_for_test();
    let dir = tempfile::tempdir().unwrap();
    let runtime = TransactionRegionRuntime::new_for_test();
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (func (export "write") (result i32)
                (tblock (result i32)
                  ((i32.tstore (i32.const 0) (i32.const 42))
                   (i32.const 1))
                  (else))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime);
    store
        .transaction_create_file_backed_storage_for_test(
            dir.path().join("tmemory.bin"),
            dir.path().join("tx-log.bin"),
            64,
        )
        .unwrap();
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write = instance
        .get_typed_func::<(), i32>(&mut store, "write")
        .unwrap();

    store
        .transaction_state_mut()
        .fail_next_commit_before_lp_for_test();
    let error = format!("{:#}", write.call(&mut store, ()).unwrap_err());
    assert!(
        error.contains("transaction test failure before commit LP"),
        "{error}"
    );
    assert_eq!(current_thread_transaction_for_test(), None);
    clear_current_thread_transaction_for_test();
}

fn transaction_object_active_startup_root_module(engine: &crate::Engine) -> crate::Module {
    transaction_test_module(
        engine,
        r#"
            (module
              (type $s (tstruct (field i32)))
              (pglobal $g (export "g") (mut (tref null $s))
                (tstruct.new $s (i32.const 7)))
              (ttable $t (export "t") 3 (tref null $s)
                (tstruct.new $s (i32.const 11)))
              (telem (ttable $t) (i32.const 1) (tref null $s)
                (tstruct.new $s (i32.const 21)))
              (tfunc (export "committed_global_is_null") (result i32)
                (tref.is_null (tglobal.get $g)))
              (tfunc (export "committed_table_is_null") (param i32) (result i32)
                (tref.is_null (ttable.get $t (local.get 0))))
              (tfunc (export "read_global") (result i32)
                (tstruct.get $s 0
                  (tref.cast_read (tref.as_non_null (tglobal.get $g)))))
              (tfunc (export "read_table") (param i32) (result i32)
                (tstruct.get $s 0
                  (tref.cast_read
                    (tref.as_non_null (ttable.get $t (local.get 0)))))))
        "#,
    )
}

fn active_startup_root_reentrant_harness(
    engine: &crate::Engine,
) -> (crate::Store<Option<crate::Instance>>, crate::Instance) {
    let root_module = transaction_object_active_startup_root_module(engine);
    let driver_module = transaction_test_module(
        engine,
        r#"
            (module
              (import "" "instantiate" (tfunc $instantiate))
              (tfunc (export "commit")
                (tcall $instantiate))
              (func (export "abort")
                (tblock
                  ((tcall $instantiate)
                   (tfail (i32.const 0)))
                  (else (drop)))))
        "#,
    );
    let mut store = crate::Store::new(engine, None);
    let mut linker = crate::Linker::new(engine);
    linker
        .func_wrap(
            "",
            "instantiate",
            move |mut caller: crate::Caller<'_, Option<crate::Instance>>| -> Result<()> {
                let transaction = caller
                    .store
                    .0
                    .transaction_state()
                    .active_transaction()
                    .unwrap();
                assert_eq!(current_thread_transaction_for_test(), Some(transaction));

                let instance = crate::Instance::new(&mut caller, &root_module, &[])?;
                let instance_id = instance.id();
                let committed_global = instance
                    .get_transactional_global(&mut caller, "g")
                    .expect("root module exports transactional global");
                let committed_table = instance
                    .get_transactional_table(&mut caller, "t")
                    .expect("root module exports transactional table");
                let read_global = instance.get_typed_func::<(), i32>(&mut caller, "read_global")?;
                let read_table = instance.get_typed_func::<i32, i32>(&mut caller, "read_table")?;

                assert!(matches!(
                    committed_global.get(&mut caller),
                    crate::Val::TransactionRef(reference) if reference.is_null()
                ));
                for element_index in [0_u64, 1, 2] {
                    assert!(matches!(
                        committed_table.get(&mut caller, element_index),
                        Some(crate::Val::TransactionRef(reference)) if reference.is_null()
                    ));
                }
                assert_eq!(read_global.call(&mut caller, ())?, 7);
                assert_eq!(read_table.call(&mut caller, 0)?, 11);
                assert_eq!(read_table.call(&mut caller, 1)?, 21);
                assert_eq!(read_table.call(&mut caller, 2)?, 11);
                assert!(matches!(
                    caller
                        .store
                        .0
                        .transaction_state()
                        .staged_global_owned(Some(instance_id), 0),
                    Some(GlobalSnapshot::TxnRef(handle)) if handle != 0
                ));
                for element_index in [0_u64, 1, 2] {
                    assert!(match caller
                        .store
                        .0
                        .transaction_state()
                        .staged_table_element_owned(Some(instance_id), 0, element_index,)
                    {
                        Some(TableElementSnapshot::GcRef(raw)) => raw != 0,
                        Some(TableElementSnapshot::TxnRef(raw)) => raw != 0,
                        _ => false,
                    });
                }
                assert!(
                    caller
                        .store
                        .0
                        .transaction_state()
                        .persistent_root_ids_for_test()
                        .is_empty(),
                    "startup staging must not publish persistent roots before commit"
                );
                let objects = caller.store.0.transaction_object_table();
                for expected in [
                    ObjectPayload::Struct(vec![ObjectValue::I32(7)]),
                    ObjectPayload::Struct(vec![ObjectValue::I32(11)]),
                    ObjectPayload::Struct(vec![ObjectValue::I32(21)]),
                ] {
                    assert!(
                        !objects
                            .live_object_ids_for_test()
                            .into_iter()
                            .any(|object_id| objects.payload(object_id).unwrap() == expected),
                        "startup root objects must not be published before commit"
                    );
                }
                *caller.data_mut() = Some(instance);
                Ok(())
            },
        )
        .unwrap();
    let driver = linker.instantiate(&mut store, &driver_module).unwrap();
    (store, driver)
}

fn count_retire_committed_linear_undo_attempts(
    events: &[persist::RecordingBackendEvent],
    chunk_start_block: u32,
) -> usize {
    events
        .iter()
        .filter(|event| {
            matches!(
                event,
                persist::RecordingBackendEvent::RetireCommittedLinearUndoChunk(chunk)
                    if *chunk == chunk_start_block
            )
        })
        .count()
}

fn count_retire_committed_linear_undo_failures(
    events: &[persist::RecordingBackendEvent],
    chunk_start_block: u32,
) -> usize {
    events
        .iter()
        .filter(|event| {
            matches!(
                event,
                persist::RecordingBackendEvent::RetireCommittedLinearUndoChunkFailed(chunk)
                    if *chunk == chunk_start_block
            )
        })
        .count()
}

fn post_commit_linear_undo_chunks_for_test(
    state: &TransactionState,
    stream: u32,
) -> Result<Vec<persist::LinearUndoChunkId>> {
    let mut chunks = state
        .post_commit_linear_undo_chunks
        .get(&stream)
        .into_iter()
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    if let Some(runtime) = state.shared_region_runtime_for_publication() {
        if let Some(shared) = runtime
            .deferred_linear_undo_cleanup_for_stream(stream, state.durable_log.cleanup_identity())?
        {
            chunks.extend(shared);
        }
    }
    // Keep duplicates so exact-count assertions still detect double ownership.
    chunks.sort_unstable();
    Ok(chunks)
}

#[test]
fn transaction_region_runtime_can_be_shared_between_stores_for_test() {
    let engine = crate::Engine::default();
    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();

    let mut first = crate::Store::new(&engine, ());
    let mut second = crate::Store::new(&engine, ());

    first.set_transaction_region_runtime_for_test(runtime.clone());
    second.set_transaction_region_runtime_for_test(runtime);

    assert!(first.transaction_region_runtime_is_same_for_test(&second));

    let first_object = first
        .transaction_object_table_mut()
        .allocate_persistent_struct_for_gc_ref(0x7000, vec![ObjectValue::I32(1)])
        .unwrap();
    let second_object = second
        .transaction_object_table_mut()
        .allocate_persistent_struct_for_gc_ref(0x7001, vec![ObjectValue::I32(2)])
        .unwrap();
    assert_ne!(first_object, second_object);
}

#[test]
fn shared_runtime_allocates_unique_persistent_object_ids_across_object_tables() {
    let runtime = TransactionRegionRuntime::new_for_test();
    let mut first = ObjectTable::default();
    first.set_shared_region_runtime(Some(runtime.clone()));
    let mut second = ObjectTable::default();
    second.set_shared_region_runtime(Some(runtime));

    let first_object = first
        .allocate_persistent_struct_for_gc_ref(0x7002, vec![ObjectValue::I32(1)])
        .unwrap();
    let second_object = second
        .allocate_persistent_struct_for_gc_ref(0x7003, vec![ObjectValue::I32(2)])
        .unwrap();

    assert_ne!(first_object, second_object);
    assert!(first_object.object_index < second_object.object_index);
}

#[test]
fn shared_runtime_persistent_allocations_ignore_local_free_list_holes() {
    let runtime = TransactionRegionRuntime::new_for_test();
    let mut first = ObjectTable::default();
    first.set_shared_region_runtime(Some(runtime.clone()));
    let mut second = ObjectTable::default();
    second.set_shared_region_runtime(Some(runtime));

    let first_hole = first.allocate(ObjectKind::Struct).unwrap();
    let second_hole = second.allocate(ObjectKind::Struct).unwrap();
    assert_eq!(first_hole, ObjectId { object_index: 0 });
    assert_eq!(second_hole, ObjectId { object_index: 0 });
    assert!(first.free(first_hole).unwrap());
    assert!(second.free(second_hole).unwrap());

    let first_object = first
        .allocate_persistent_struct_for_gc_ref(0x7004, vec![ObjectValue::I32(1)])
        .unwrap();
    let second_object = second
        .allocate_persistent_struct_for_gc_ref(0x7005, vec![ObjectValue::I32(2)])
        .unwrap();

    assert_ne!(first_object, first_hole);
    assert_ne!(second_object, second_hole);
    assert_ne!(first_object, second_object);
}

#[test]
fn two_stores_attach_to_same_transaction_region_runtime() {
    let engine = crate::Engine::default();
    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let config = TransactionConfig::default();

    let mut first = crate::Store::new(&engine, ());
    let mut second = crate::Store::new(&engine, ());

    first
        .transaction_attach_region_runtime_for_test(runtime.clone(), config.clone())
        .unwrap();
    second
        .transaction_attach_region_runtime_for_test(runtime, config.clone())
        .unwrap();

    assert!(first.transaction_region_runtime_is_same_for_test(&second));
    assert_eq!(first.as_store_opaque().transaction_config(), &config);
    assert_eq!(second.as_store_opaque().transaction_config(), &config);
}

#[test]
fn stores_have_distinct_transaction_region_runtimes_by_default() {
    let engine = crate::Engine::default();
    let first = crate::Store::new(&engine, ());
    let second = crate::Store::new(&engine, ());

    assert!(!first.transaction_region_runtime_is_same_for_test(&second));
}

#[test]
fn persistent_object_directory_entry_rejects_wrong_object_id() {
    let _location = PersistentObjectRecordLocation {
        data_block: 0,
        data_offset: 0,
        data_record_offset: 0,
        record_len: 0,
    };
    let _: Option<PersistentObjectRecordSource> = None;

    let entry = PersistentObjectDirectoryEntry {
        object_id: ObjectId { object_index: 7 },
        kind: ObjectKind::Struct,
        directory_version: 3,
        record_version: 2,
        type_layout_id: 1,
        runtime_type_index: None,
        record_source: None,
    };

    assert!(
        entry
            .ensure_matches_object(ObjectId { object_index: 8 })
            .is_err()
    );
}

#[test]
fn shared_runtime_rejects_duplicate_persistent_object_reservation() {
    let runtime = TransactionRegionRuntime::new_for_test();
    let object = ObjectId { object_index: 41 };

    runtime
        .reserve_persistent_object_metadata(
            object,
            ObjectKind::Struct,
            TypeLayoutId::DEFAULT_STRUCT.get(),
        )
        .unwrap();
    runtime
        .reserve_persistent_object_metadata(
            object,
            ObjectKind::Struct,
            TypeLayoutId::DEFAULT_STRUCT.get(),
        )
        .unwrap();
    assert!(
        runtime
            .persistent_object_directory_entry(object)
            .unwrap()
            .is_none()
    );
    assert!(
        runtime
            .reserve_persistent_object_metadata(
                object,
                ObjectKind::Array,
                TypeLayoutId::DEFAULT_ARRAY.get(),
            )
            .is_err()
    );
    assert!(
        runtime
            .reserve_persistent_object_metadata(
                object,
                ObjectKind::Struct,
                TypeLayoutId::DEFAULT_ARRAY.get(),
            )
            .is_err()
    );
    assert!(
        runtime
            .install_persistent_object_directory_entries([PersistentObjectDirectoryEntry {
                object_id: object,
                kind: ObjectKind::Array,
                directory_version: 0,
                record_version: 1,
                type_layout_id: TypeLayoutId::DEFAULT_ARRAY.get(),
                runtime_type_index: None,
                record_source: None,
            }])
            .is_err()
    );
    let installed = runtime
        .install_persistent_object_directory_entries([PersistentObjectDirectoryEntry {
            object_id: object,
            kind: ObjectKind::Struct,
            directory_version: 0,
            record_version: 1,
            type_layout_id: TypeLayoutId::DEFAULT_STRUCT.get(),
            runtime_type_index: None,
            record_source: None,
        }])
        .unwrap();
    assert_eq!(installed.len(), 1);
    assert_eq!(
        runtime
            .persistent_object_directory_entry(object)
            .unwrap()
            .unwrap()
            .kind,
        ObjectKind::Struct
    );
}

#[test]
fn shared_object_directory_keeps_highest_record_version() {
    let runtime = TransactionRegionRuntime::default();
    let object = ObjectId { object_index: 11 };

    let installed = runtime
        .install_persistent_object_directory_entries([PersistentObjectDirectoryEntry {
            object_id: object,
            kind: ObjectKind::Struct,
            directory_version: 0,
            record_version: 2,
            type_layout_id: 1,
            runtime_type_index: None,
            record_source: None,
        }])
        .unwrap();
    assert_eq!(installed.len(), 1);
    let first_directory_version = installed[0].directory_version;

    runtime
        .install_persistent_object_directory_entries([PersistentObjectDirectoryEntry {
            object_id: object,
            kind: ObjectKind::Struct,
            directory_version: 0,
            record_version: 1,
            type_layout_id: 1,
            runtime_type_index: None,
            record_source: None,
        }])
        .unwrap();

    let equal_installed = runtime
        .install_persistent_object_directory_entries([PersistentObjectDirectoryEntry {
            object_id: object,
            kind: ObjectKind::Struct,
            directory_version: 0,
            record_version: 2,
            type_layout_id: 1,
            runtime_type_index: None,
            record_source: None,
        }])
        .unwrap();
    assert_eq!(equal_installed.len(), 1);
    assert_eq!(
        equal_installed[0].directory_version,
        first_directory_version
    );

    let entry = runtime
        .persistent_object_directory_entry(object)
        .unwrap()
        .unwrap();
    assert_eq!(entry.record_version, 2);
    assert_eq!(entry.directory_version, first_directory_version);
}

#[test]
fn shared_runtime_object_directory_version_is_authoritative() {
    let runtime = TransactionRegionRuntime::default();
    let object = ObjectId { object_index: 19 };

    runtime
        .install_persistent_object_directory_entries([PersistentObjectDirectoryEntry {
            object_id: object,
            kind: ObjectKind::Struct,
            directory_version: 0,
            record_version: 1,
            type_layout_id: 1,
            runtime_type_index: None,
            record_source: None,
        }])
        .unwrap();

    let version = runtime.persistent_object_directory_version(object).unwrap();
    assert!(version > 0);
}

#[test]
fn persistent_gc_excludes_user_transaction_commits() {
    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_user_transaction_region_for_test().unwrap();

    let gc_result = runtime.begin_persistent_gc_for_test();
    assert!(gc_result.is_err());

    drop(permit);
    assert!(runtime.begin_persistent_gc_for_test().is_ok());
}

#[test]
fn user_transaction_region_permits_can_overlap() {
    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let first = runtime.begin_user_transaction_region_for_test().unwrap();
    let second = runtime.begin_user_transaction_region_for_test().unwrap();

    assert!(runtime.begin_persistent_gc_for_test().is_err());

    drop(first);
    assert!(runtime.begin_persistent_gc_for_test().is_err());

    drop(second);
    assert!(runtime.begin_persistent_gc_for_test().is_ok());
}

#[test]
fn persistent_gc_region_permit_is_exclusive() {
    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test().unwrap();

    assert!(runtime.begin_persistent_gc_for_test().is_err());
    assert!(runtime.begin_user_transaction_region_for_test().is_err());

    drop(permit);
    assert!(runtime.begin_persistent_gc_for_test().is_ok());
}

#[test]
fn shared_region_runtime_allocates_unique_transaction_ids_across_threads() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let barrier = Arc::new(Barrier::new(2));

    let first_runtime = runtime.clone();
    let first_barrier = barrier.clone();
    let first = thread::spawn(move || {
        first_barrier.wait();
        first_runtime.allocate_transaction_id_for_test().unwrap()
    });

    let second_runtime = runtime.clone();
    let second_barrier = barrier.clone();
    let second = thread::spawn(move || {
        second_barrier.wait();
        second_runtime.allocate_transaction_id_for_test().unwrap()
    });

    let first = first.join().unwrap();
    let second = second.join().unwrap();

    assert_ne!(first, second);
}

#[test]
fn shared_region_runtime_assigns_distinct_log_segments_to_threads() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let barrier = Arc::new(Barrier::new(2));

    let first_runtime = runtime.clone();
    let first_barrier = barrier.clone();
    let first = thread::spawn(move || {
        first_barrier.wait();
        first_runtime
            .current_thread_log_segment_for_test()
            .unwrap()
            .stream_id()
    });

    let second_runtime = runtime.clone();
    let second_barrier = barrier.clone();
    let second = thread::spawn(move || {
        second_barrier.wait();
        second_runtime
            .current_thread_log_segment_for_test()
            .unwrap()
            .stream_id()
    });

    let first = first.join().unwrap();
    let second = second.join().unwrap();

    assert_ne!(first, second);
}

#[test]
fn shared_region_runtime_issues_fresh_names_after_release() {
    use std::thread;

    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();

    let first_runtime = runtime.clone();
    let first = thread::spawn(move || {
        let segment = first_runtime
            .current_thread_log_segment_for_test()
            .unwrap()
            .stream_id();
        first_runtime
            .release_current_thread_log_segment_for_test()
            .unwrap();
        segment
    });
    let first = first.join().unwrap();

    assert_eq!(runtime.thread_log_segment_count_for_test().unwrap(), 0);
    assert_eq!(
        runtime.next_durable_stream_id_for_test().unwrap(),
        first + 1
    );

    let second_runtime = runtime.clone();
    let second = thread::spawn(move || {
        let segment = second_runtime
            .current_thread_log_segment_for_test()
            .unwrap()
            .stream_id();
        second_runtime
            .release_current_thread_log_segment_for_test()
            .unwrap();
        segment
    });
    let second = second.join().unwrap();

    assert!(second > first);
    assert_eq!(runtime.thread_log_segment_count_for_test().unwrap(), 0);
    assert_eq!(
        runtime.next_durable_stream_id_for_test().unwrap(),
        second + 1
    );
}

#[test]
fn shared_region_runtime_uses_thread_log_segments_for_tmemory_publication() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    clear_current_thread_transaction_for_test();

    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let ready_barrier = Arc::new(Barrier::new(2));
    let segment_barrier = Arc::new(Barrier::new(2));

    let spawn_commit = |runtime: TransactionRegionRuntime,
                        ready_barrier: Arc<Barrier>,
                        segment_barrier: Arc<Barrier>,
                        addr: u64,
                        new_bytes: [u8; 4]|
     -> thread::JoinHandle<(u32, u32, Vec<crate::vm::TxLogEntry>)> {
        thread::spawn(move || {
            let dir = tempfile::tempdir().unwrap();
            let tmemory_path = dir.path().join("tmemory.bin");
            let mut tmemory = crate::runtime::vm::TMemory::new(
                TransactionConfig::with_file_backed_tmemory_path(tmemory_path).unwrap(),
                1,
                Some(1),
            )
            .unwrap();
            tmemory
                .commit_staged_tmemory_granule(0, &vec![0x11; TMEMORY_GRANULE_SIZE])
                .unwrap();

            let mut state = TransactionState::default();
            let transaction = state.begin_with_region_runtime(&runtime).unwrap();
            state
                .stage_tmemory_write_for_test(0, 0, addr, &new_bytes, &tmemory)
                .unwrap();

            ready_barrier.wait();

            let (stream_id, _) = state.durable_publication_ids().unwrap();
            let txid = u32::try_from(transaction.as_raw()).unwrap();
            assert_ne!(stream_id, txid);
            segment_barrier.wait();
            assert!(state.commit_tmemory_for_test(&mut tmemory).unwrap());
            let entries = state.durable_log_entries_for_test(stream_id);
            state.clear_active().unwrap();

            (stream_id, txid, entries)
        })
    };

    let first = spawn_commit(
        runtime.clone(),
        ready_barrier.clone(),
        segment_barrier.clone(),
        0,
        [1, 2, 3, 4],
    );
    let second = spawn_commit(
        runtime.clone(),
        ready_barrier,
        segment_barrier,
        u64::try_from(TMEMORY_GRANULE_SIZE).unwrap(),
        [5, 6, 7, 8],
    );

    let (first_stream_id, first_txid, first_entries) = first.join().unwrap();
    let (second_stream_id, second_txid, second_entries) = second.join().unwrap();

    assert_ne!(first_stream_id, second_stream_id);
    assert_ne!(first_txid, second_txid);
    assert_eq!(first_entries.len(), 1);
    assert_eq!(first_entries[0].tx_meta & 1, 1);
    assert_eq!(first_entries[0].tx_meta >> 1, first_txid);
    assert_eq!(
        first_entries[0].role().unwrap(),
        linear_memory_image_role()
    );
    assert_eq!(second_entries.len(), 1);
    assert_eq!(second_entries[0].tx_meta & 1, 1);
    assert_eq!(second_entries[0].tx_meta >> 1, second_txid);
    assert_eq!(
        second_entries[0].role().unwrap(),
        linear_memory_image_role()
    );

    clear_current_thread_transaction_for_test();
}

#[cfg(all(unix, has_virtual_memory))]
#[test]
fn shared_region_runtime_file_backed_tmemory_recovers_commits_from_two_stores() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    clear_current_thread_transaction_for_test();

    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let runtime =
        crate::runtime::transaction::TransactionRegionRuntime::create_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
            64,
        )
        .unwrap();
    let barrier = Arc::new(Barrier::new(2));

    let spawn_commit = |runtime: TransactionRegionRuntime,
                        barrier: Arc<Barrier>,
                        addr: i32,
                        value: i32|
     -> thread::JoinHandle<()> {
        thread::spawn(move || {
            clear_current_thread_transaction_for_test();

            let engine = crate::Engine::default();
            let module = transaction_test_module(
                &engine,
                r#"
                    (module
                      (tmemory 1)
                      (tfunc (export "write") (param i32 i32)
                        (i32.tstore (local.get 0) (local.get 1))))
                "#,
            );
            let mut store = crate::Store::new(&engine, ());
            store.set_transaction_region_runtime_for_test(runtime);
            let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
            let write = instance
                .get_typed_func::<(i32, i32), ()>(&mut store, "write")
                .unwrap();

            barrier.wait();
            write.call(&mut store, (addr, value)).unwrap();
            clear_current_thread_transaction_for_test();
        })
    };

    let first = spawn_commit(runtime.clone(), barrier.clone(), 0, 0x4433_2211);
    let second = spawn_commit(
        runtime.clone(),
        barrier,
        i32::try_from(TMEMORY_GRANULE_SIZE).unwrap(),
        i32::from_le_bytes([0x55, 0x66, 0x77, 0x08]),
    );
    first.join().unwrap();
    second.join().unwrap();
    // Both worker Stores have exited; release the final execution owner before
    // modeling a fresh runtime restart against the same durable files.
    drop(runtime);

    let reopened_runtime =
        crate::runtime::transaction::TransactionRegionRuntime::open_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
        )
        .unwrap();
    let engine = crate::Engine::default();
    let mut reopened_store = crate::Store::new(&engine, ());
    reopened_store.set_transaction_region_runtime_for_test(reopened_runtime);
    let reopened = reopened_store
        .transaction_recover_file_backed_tmemory_for_test(1, Some(1))
        .unwrap();

    assert_eq!(
        reopened.read_committed(0..4).unwrap(),
        vec![0x11, 0x22, 0x33, 0x44]
    );
    assert_eq!(
        reopened
            .read_committed(TMEMORY_GRANULE_SIZE..TMEMORY_GRANULE_SIZE + 4)
            .unwrap(),
        vec![0x55, 0x66, 0x77, 0x08]
    );

    clear_current_thread_transaction_for_test();
}

/// A Store attaching to a shared runtime while another Store holds its commit's
/// publication lease joins the live cohort authority instead of failing (the
/// old cold restoration refused, at random in the threaded integration tests).
/// The lease is pinned by preparing the publication from a host call inside the
/// writer's transaction; the commit then reuses it. Cold restoration itself
/// still refuses the busy cohort, and accepts it once the commit is done.
#[cfg(all(unix, has_virtual_memory))]
#[test]
fn shared_region_runtime_store_attaches_while_another_store_holds_publication_lease() {
    use crate::{Caller, Func, Linker, Store};
    use std::sync::Mutex;

    clear_current_thread_transaction_for_test();

    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let runtime =
        crate::runtime::transaction::TransactionRegionRuntime::create_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
            64,
        )
        .unwrap();
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "host" "attach" (tfunc $attach))
              (tmemory 1)
              (tfunc (export "write") (param i32 i32)
                (i32.tstore (local.get 0) (local.get 1)))
              (tfunc (export "write_then_attach") (param i32 i32)
                (i32.tstore (local.get 0) (local.get 1))
                (tcall $attach)))
        "#,
    );
    const COLD_REFUSAL: &str = "cold writer restoration requires idle nonquarantined cohort";

    let mut first = Store::new(&engine, ());
    first.adopt_shared_runtime_for_test(runtime.clone()).unwrap();
    let attached = Arc::new(Mutex::new(None::<Store<()>>));
    let attach = {
        let engine = engine.clone();
        let runtime = runtime.clone();
        let tx_log_path = tx_log_path.clone();
        let attached = attached.clone();
        Func::wrap(&mut first, move |mut caller: Caller<'_, ()>| -> Result<()> {
            // Take this commit's publication lease now; the commit reuses it.
            caller
                .as_context_mut()
                .0
                .transaction_state_mut()
                .durable_publication_ids()?;
            let cold = crate::runtime::transaction::TxDurableLog::open_file_backed_for_execution(
                &tx_log_path,
                runtime.storage_execution_owner()?,
            )
            .err()
            .map(|error| format!("{error:#}"));
            ensure!(
                cold.as_deref().is_some_and(|error| error.contains(COLD_REFUSAL)),
                "cold restoration accepted a cohort with a live lease: {cold:?}"
            );
            let mut second = Store::new(&engine, ());
            second.adopt_shared_runtime_for_test(runtime.clone())?;
            *attached.lock().unwrap() = Some(second);
            Ok(())
        })
    };
    let mut linker = Linker::new(&engine);
    linker.define(&mut first, "host", "attach", attach).unwrap();
    let instance = linker.instantiate(&mut first, &module).unwrap();
    instance
        .get_typed_func::<(i32, i32), ()>(&mut first, "write_then_attach")
        .unwrap()
        .call(&mut first, (0, 0x4433_2211))
        .unwrap();
    clear_current_thread_transaction_for_test();

    let mut second = attached.lock().unwrap().take().expect("attached store");
    let mut linker = Linker::new(&engine);
    let unused = Func::wrap(&mut second, || {});
    linker.define(&mut second, "host", "attach", unused).unwrap();
    let instance = linker.instantiate(&mut second, &module).unwrap();
    instance
        .get_typed_func::<(i32, i32), ()>(&mut second, "write")
        .unwrap()
        .call(
            &mut second,
            (
                i32::try_from(TMEMORY_GRANULE_SIZE).unwrap(),
                i32::from_le_bytes([0x55, 0x66, 0x77, 0x08]),
            ),
        )
        .unwrap();
    clear_current_thread_transaction_for_test();

    // Idle again: cold restoration is accepted.
    drop(
        crate::runtime::transaction::TxDurableLog::open_file_backed_for_execution(
            &tx_log_path,
            runtime.storage_execution_owner().unwrap(),
        )
        .unwrap(),
    );
    drop(second);
    drop(first);
    drop(runtime);

    let reopened_runtime =
        crate::runtime::transaction::TransactionRegionRuntime::open_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
        )
        .unwrap();
    let mut reopened_store = Store::new(&engine, ());
    reopened_store.set_transaction_region_runtime_for_test(reopened_runtime);
    let reopened = reopened_store
        .transaction_recover_file_backed_tmemory_for_test(1, Some(1))
        .unwrap();
    assert_eq!(
        reopened.read_committed(0..4).unwrap(),
        vec![0x11, 0x22, 0x33, 0x44]
    );
    assert_eq!(
        reopened
            .read_committed(TMEMORY_GRANULE_SIZE..TMEMORY_GRANULE_SIZE + 4)
            .unwrap(),
        vec![0x55, 0x66, 0x77, 0x08]
    );

    clear_current_thread_transaction_for_test();
}

#[cfg(all(unix, has_virtual_memory))]
#[test]
fn shared_region_runtime_late_store_adopts_existing_file_backed_tmemory_after_grow() {
    clear_current_thread_transaction_for_test();

    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let runtime =
        crate::runtime::transaction::TransactionRegionRuntime::create_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
            64,
        )
        .unwrap();
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "size") (result i32)
                (tmemory.size))
              (tfunc (export "grow") (param i32) (result i32)
                (tmemory.grow (local.get 0)))
              (tfunc (export "write") (param i32 i32)
                (i32.tstore (local.get 0) (local.get 1)))
              (tfunc (export "read") (param i32) (result i32)
                (i32.tload (local.get 0))))
        "#,
    );

    let grown_addr = 64 * 1024;
    let expected = 0x4433_2211;

    let mut first_store = crate::Store::new(&engine, ());
    first_store.set_transaction_region_runtime_for_test(runtime.clone());
    let first_instance = crate::Instance::new(&mut first_store, &module, &[]).unwrap();
    let grow = first_instance
        .get_typed_func::<i32, i32>(&mut first_store, "grow")
        .unwrap();
    let write = first_instance
        .get_typed_func::<(i32, i32), ()>(&mut first_store, "write")
        .unwrap();
    assert_eq!(grow.call(&mut first_store, 1).unwrap(), 1);
    write
        .call(&mut first_store, (grown_addr, expected))
        .unwrap();

    let mut second_store = crate::Store::new(&engine, ());
    second_store.set_transaction_region_runtime_for_test(runtime);
    let second_instance = crate::Instance::new(&mut second_store, &module, &[]).unwrap();
    let size = second_instance
        .get_typed_func::<(), i32>(&mut second_store, "size")
        .unwrap();
    let read = second_instance
        .get_typed_func::<i32, i32>(&mut second_store, "read")
        .unwrap();

    assert_eq!(size.call(&mut second_store, ()).unwrap(), 2);
    assert_eq!(read.call(&mut second_store, grown_addr).unwrap(), expected);

    clear_current_thread_transaction_for_test();
}

#[cfg(all(unix, has_virtual_memory))]
#[test]
fn two_stores_share_transactional_linear_memory_backend_bytes() {
    clear_current_thread_transaction_for_test();

    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let runtime =
        crate::runtime::transaction::TransactionRegionRuntime::create_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
            64,
        )
        .unwrap();
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "write") (param i32 i32)
                (i32.tstore (local.get 0) (local.get 1)))
              (tfunc (export "read") (param i32) (result i32)
                (i32.tload (local.get 0))))
        "#,
    );

    let addr = 64;
    let expected = 0x4433_2211;

    let mut first_store = crate::Store::new(&engine, ());
    first_store.set_transaction_region_runtime_for_test(runtime.clone());
    let first_instance = crate::Instance::new(&mut first_store, &module, &[]).unwrap();
    let write = first_instance
        .get_typed_func::<(i32, i32), ()>(&mut first_store, "write")
        .unwrap();
    write.call(&mut first_store, (addr, expected)).unwrap();

    let mut second_store = crate::Store::new(&engine, ());
    second_store.set_transaction_region_runtime_for_test(runtime);
    let second_instance = crate::Instance::new(&mut second_store, &module, &[]).unwrap();
    let read = second_instance
        .get_typed_func::<i32, i32>(&mut second_store, "read")
        .unwrap();

    assert_eq!(read.call(&mut second_store, addr).unwrap(), expected);

    clear_current_thread_transaction_for_test();
}

#[cfg(all(unix, has_virtual_memory))]
#[test]
fn shared_region_runtime_shared_file_backed_tmemory_uses_physical_owner_key_across_stores() {
    clear_current_thread_transaction_for_test();

    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let runtime =
        crate::runtime::transaction::TransactionRegionRuntime::create_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
            64,
        )
        .unwrap();
    let engine = crate::Engine::default();
    let dummy_module = transaction_test_module(
        &engine,
        r#"
            (module
              (func (export "noop")))
        "#,
    );
    let tmemory_module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1 10)
              (tfunc (export "size") (result i32)
                (tmemory.size))
              (tfunc (export "grow") (param i32) (result i32)
                (tmemory.grow (local.get 0))))
        "#,
    );

    let mut first_store = crate::Store::new(&engine, ());
    first_store.set_transaction_region_runtime_for_test(runtime.clone());
    let _dummy = crate::Instance::new(&mut first_store, &dummy_module, &[]).unwrap();
    let first_instance = crate::Instance::new(&mut first_store, &tmemory_module, &[]).unwrap();
    let first_grow = first_instance
        .get_typed_func::<i32, i32>(&mut first_store, "grow")
        .unwrap();
    assert_eq!(first_grow.call(&mut first_store, 1).unwrap(), 1);
    let first_instance_id = first_instance.id();
    drop(first_store);

    let mut second_store = crate::Store::new(&engine, ());
    second_store.set_transaction_region_runtime_for_test(runtime.clone());
    let second_instance = crate::Instance::new(&mut second_store, &tmemory_module, &[]).unwrap();
    let second_size = second_instance
        .get_typed_func::<(), i32>(&mut second_store, "size")
        .unwrap();
    let second_grow = second_instance
        .get_typed_func::<i32, i32>(&mut second_store, "grow")
        .unwrap();
    let second_instance_id = second_instance.id();

    assert_ne!(first_instance_id, second_instance_id);
    assert_eq!(second_size.call(&mut second_store, ()).unwrap(), 2);
    assert_eq!(second_grow.call(&mut second_store, 1).unwrap(), 2);
    drop(second_store);
    // This is a restart after both Stores exit, not a foreign concurrent open.
    drop(runtime);

    let recovered =
        crate::runtime::vm::block_region::reopen_and_recover_file_backed_region_for_test(
            &tx_log_path,
        )
        .unwrap();
    assert_eq!(
        recovered.committed_file_backed_tmemory_pages().unwrap(),
        Some(3)
    );
    assert_eq!(recovered.tmemory_size_winners.len(), 1);
    assert_eq!(recovered.tmemory_size_winners[0].owner_instance, None);
    assert_eq!(
        recovered.winners[0].logical_id,
        crate::runtime::vm::pack_tmemory_size_logical_id(None, 0).unwrap()
    );

    let reopened_runtime =
        crate::runtime::transaction::TransactionRegionRuntime::open_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
        )
        .unwrap();
    let mut reopened_store = crate::Store::new(&engine, ());
    reopened_store.set_transaction_region_runtime_for_test(reopened_runtime);
    let reopened_instance =
        crate::Instance::new(&mut reopened_store, &tmemory_module, &[]).unwrap();
    let reopened_size = reopened_instance
        .get_typed_func::<(), i32>(&mut reopened_store, "size")
        .unwrap();

    assert_eq!(reopened_size.call(&mut reopened_store, ()).unwrap(), 3);

    clear_current_thread_transaction_for_test();
}

#[cfg(all(unix, has_virtual_memory))]
#[test]
fn shared_region_runtime_store_adoption_waits_for_file_backed_tmemory_write_lock() {
    use std::sync::mpsc::{RecvTimeoutError, channel};
    use std::thread;
    use std::time::Duration;

    clear_current_thread_transaction_for_test();

    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let runtime =
        crate::runtime::transaction::TransactionRegionRuntime::create_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
            64,
        )
        .unwrap();
    let engine = crate::Engine::default();
    let module = transaction_test_module(&engine, "(module (tmemory 1))");

    let mut first_store = crate::Store::new(&engine, ());
    first_store.set_transaction_region_runtime_for_test(runtime.clone());
    let _instance = crate::Instance::new(&mut first_store, &module, &[]).unwrap();
    drop(first_store);

    let (ready_tx, ready_rx) = channel();
    let (done_tx, done_rx) = channel();
    let runtime_for_thread = runtime.clone();

    let mut handle = None;

    runtime
        .with_shared_file_backed_tmemory_commit_write_lock(|| {
            handle = Some(thread::spawn(move || {
                clear_current_thread_transaction_for_test();

                let engine = crate::Engine::default();
                let mut store = crate::Store::new(&engine, ());
                ready_tx.send(()).unwrap();
                store.set_transaction_region_runtime_for_test(runtime_for_thread);
                done_tx.send(()).unwrap();

                clear_current_thread_transaction_for_test();
            }));
            ready_rx.recv().unwrap();
            assert_eq!(
                done_rx.recv_timeout(Duration::from_millis(50)),
                Err(RecvTimeoutError::Timeout)
            );
            Ok(())
        })
        .unwrap();

    done_rx.recv().unwrap();
    handle.take().unwrap().join().unwrap();

    clear_current_thread_transaction_for_test();
}

#[cfg(all(unix, has_virtual_memory))]
#[test]
fn shared_region_runtime_restart_keeps_file_backed_tmemory_min_size_when_max_is_larger() {
    clear_current_thread_transaction_for_test();

    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let runtime =
        crate::runtime::transaction::TransactionRegionRuntime::create_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
            64,
        )
        .unwrap();
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1 10)
              (tfunc (export "size") (result i32)
                (tmemory.size)))
        "#,
    );

    let mut first_store = crate::Store::new(&engine, ());
    first_store.set_transaction_region_runtime_for_test(runtime);
    let first_instance = crate::Instance::new(&mut first_store, &module, &[]).unwrap();
    let size = first_instance
        .get_typed_func::<(), i32>(&mut first_store, "size")
        .unwrap();
    assert_eq!(size.call(&mut first_store, ()).unwrap(), 1);
    drop(first_store);

    let reopened_runtime =
        crate::runtime::transaction::TransactionRegionRuntime::open_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
        )
        .unwrap();
    let mut reopened_store = crate::Store::new(&engine, ());
    reopened_store.set_transaction_region_runtime_for_test(reopened_runtime);
    let reopened_instance = crate::Instance::new(&mut reopened_store, &module, &[]).unwrap();
    let reopened_size = reopened_instance
        .get_typed_func::<(), i32>(&mut reopened_store, "size")
        .unwrap();

    assert_eq!(reopened_size.call(&mut reopened_store, ()).unwrap(), 1);

    clear_current_thread_transaction_for_test();
}

#[cfg(all(unix, has_virtual_memory))]
#[test]
fn shared_region_runtime_restart_recovers_grown_file_backed_tmemory_size_with_max_limit() {
    clear_current_thread_transaction_for_test();

    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let runtime =
        crate::runtime::transaction::TransactionRegionRuntime::create_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
            64,
        )
        .unwrap();
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1 10)
              (tfunc (export "size") (result i32)
                (tmemory.size))
              (tfunc (export "grow") (param i32) (result i32)
                (tmemory.grow (local.get 0)))
              (tfunc (export "write") (param i32 i32)
                (i32.tstore (local.get 0) (local.get 1)))
              (tfunc (export "read") (param i32) (result i32)
                (i32.tload (local.get 0))))
        "#,
    );

    let grown_addr = 64 * 1024;
    let expected = 0x5566_7788;

    let mut first_store = crate::Store::new(&engine, ());
    first_store.set_transaction_region_runtime_for_test(runtime);
    let first_instance = crate::Instance::new(&mut first_store, &module, &[]).unwrap();
    let grow = first_instance
        .get_typed_func::<i32, i32>(&mut first_store, "grow")
        .unwrap();
    let write = first_instance
        .get_typed_func::<(i32, i32), ()>(&mut first_store, "write")
        .unwrap();
    assert_eq!(grow.call(&mut first_store, 1).unwrap(), 1);
    write
        .call(&mut first_store, (grown_addr, expected))
        .unwrap();
    drop(first_store);

    let reopened_runtime =
        crate::runtime::transaction::TransactionRegionRuntime::open_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
        )
        .unwrap();
    let mut reopened_store = crate::Store::new(&engine, ());
    reopened_store.set_transaction_region_runtime_for_test(reopened_runtime);
    let reopened_instance = crate::Instance::new(&mut reopened_store, &module, &[]).unwrap();
    let size = reopened_instance
        .get_typed_func::<(), i32>(&mut reopened_store, "size")
        .unwrap();
    let read = reopened_instance
        .get_typed_func::<i32, i32>(&mut reopened_store, "read")
        .unwrap();

    assert_eq!(size.call(&mut reopened_store, ()).unwrap(), 2);
    assert_eq!(
        read.call(&mut reopened_store, grown_addr).unwrap(),
        expected
    );

    clear_current_thread_transaction_for_test();
}

#[cfg(all(unix, has_virtual_memory))]
#[test]
fn shared_region_runtime_restart_recovers_grow_only_file_backed_tmemory_size_with_max_limit() {
    clear_current_thread_transaction_for_test();

    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let runtime =
        crate::runtime::transaction::TransactionRegionRuntime::create_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
            64,
        )
        .unwrap();
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1 10)
              (tfunc (export "size") (result i32)
                (tmemory.size))
              (tfunc (export "grow") (param i32) (result i32)
                (tmemory.grow (local.get 0))))
        "#,
    );

    let mut first_store = crate::Store::new(&engine, ());
    first_store.set_transaction_region_runtime_for_test(runtime);
    let first_instance = crate::Instance::new(&mut first_store, &module, &[]).unwrap();
    let grow = first_instance
        .get_typed_func::<i32, i32>(&mut first_store, "grow")
        .unwrap();
    assert_eq!(grow.call(&mut first_store, 1).unwrap(), 1);
    drop(first_store);

    let reopened_runtime =
        crate::runtime::transaction::TransactionRegionRuntime::open_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
        )
        .unwrap();
    let mut reopened_store = crate::Store::new(&engine, ());
    reopened_store.set_transaction_region_runtime_for_test(reopened_runtime);
    let reopened_instance = crate::Instance::new(&mut reopened_store, &module, &[]).unwrap();
    let size = reopened_instance
        .get_typed_func::<(), i32>(&mut reopened_store, "size")
        .unwrap();

    assert_eq!(size.call(&mut reopened_store, ()).unwrap(), 2);

    clear_current_thread_transaction_for_test();
}

#[cfg(all(unix, has_virtual_memory))]
#[test]
fn shared_region_runtime_restart_recovers_grown_file_backed_tmemory_size() {
    clear_current_thread_transaction_for_test();

    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let runtime =
        crate::runtime::transaction::TransactionRegionRuntime::create_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
            64,
        )
        .unwrap();
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "size") (result i32)
                (tmemory.size))
              (tfunc (export "grow") (param i32) (result i32)
                (tmemory.grow (local.get 0)))
              (tfunc (export "write") (param i32 i32)
                (i32.tstore (local.get 0) (local.get 1)))
              (tfunc (export "read") (param i32) (result i32)
                (i32.tload (local.get 0))))
        "#,
    );

    let grown_addr = 64 * 1024;
    let expected = 0x1122_3344;

    let mut first_store = crate::Store::new(&engine, ());
    first_store.set_transaction_region_runtime_for_test(runtime);
    let first_instance = crate::Instance::new(&mut first_store, &module, &[]).unwrap();
    let grow = first_instance
        .get_typed_func::<i32, i32>(&mut first_store, "grow")
        .unwrap();
    let write = first_instance
        .get_typed_func::<(i32, i32), ()>(&mut first_store, "write")
        .unwrap();
    assert_eq!(grow.call(&mut first_store, 1).unwrap(), 1);
    write
        .call(&mut first_store, (grown_addr, expected))
        .unwrap();
    drop(first_store);

    let reopened_runtime =
        crate::runtime::transaction::TransactionRegionRuntime::open_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
        )
        .unwrap();
    let mut reopened_store = crate::Store::new(&engine, ());
    reopened_store.set_transaction_region_runtime_for_test(reopened_runtime);
    let reopened_instance = crate::Instance::new(&mut reopened_store, &module, &[]).unwrap();
    let size = reopened_instance
        .get_typed_func::<(), i32>(&mut reopened_store, "size")
        .unwrap();
    let read = reopened_instance
        .get_typed_func::<i32, i32>(&mut reopened_store, "read")
        .unwrap();

    assert_eq!(size.call(&mut reopened_store, ()).unwrap(), 2);
    assert_eq!(
        read.call(&mut reopened_store, grown_addr).unwrap(),
        expected
    );

    clear_current_thread_transaction_for_test();
}

#[test]
fn shared_region_runtime_pre_lp_failure_retires_log_segment() {
    clear_current_thread_transaction_for_test();

    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "write")
                (i32.tstore (i32.const 0) (i32.const 42))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    store
        .transaction_create_file_backed_storage_for_test(tmemory_path, tx_log_path, 64)
        .unwrap();
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();

    store
        .transaction_state_mut()
        .fail_next_commit_before_lp_for_test();
    assert!(write.call(&mut store, ()).is_err());
    assert_eq!(current_thread_transaction_for_test(), None);
    assert_eq!(runtime.thread_log_segment_count_for_test().unwrap(), 0);
    let retired = runtime.retired_log_segment_stream_ids_for_test().unwrap();
    assert_eq!(retired.len(), 1);
    let initial_stream_id = retired[0];
    #[cfg(all(
        not(feature = "transaction-mvcc"),
        not(feature = "transaction-cc-strict-2pl")
    ))]
    {
        assert_eq!(
            runtime.optimistic_certification_counts_for_test().unwrap(),
            (1, 0)
        );
        single_version_certification_assert_runtime_quiescent(&runtime);
    }

    let next_runtime = runtime.clone();
    let next = std::thread::spawn(move || {
        let stream_id = next_runtime
            .current_thread_log_segment_for_test()
            .unwrap()
            .stream_id();
        next_runtime
            .release_current_thread_log_segment_for_test()
            .unwrap();
        stream_id
    });
    let next_stream_id = next.join().unwrap();

    assert_ne!(next_stream_id, initial_stream_id);
    assert_eq!(runtime.thread_log_segment_count_for_test().unwrap(), 0);
    assert_eq!(
        runtime.next_durable_stream_id_for_test().unwrap(),
        next_stream_id + 1
    );

    clear_current_thread_transaction_for_test();
}

#[test]
fn object_publication_fences_its_log_entries_before_the_commit_lp() {
    use crate::runtime::transaction::persist::RecordingBackendEvent;

    clear_current_thread_transaction_for_test();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let (durable_log, events) = TxDurableLog::recording_backend_for_test();
    let mut state = TransactionState::default();
    state.durable_log = durable_log;
    let mut objects = ObjectTable::default();
    state.begin_with_region_runtime(&runtime).unwrap();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x7a0, vec![ObjectValue::I32(1)])
        .unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(2))
        .unwrap();
    let mut publications = Vec::new();
    state
        .commit_object_payloads_into(&mut objects, &mut publications)
        .unwrap();
    assert!(!publications.is_empty());
    let (stream, txid) = state.prepare_publication_for_test().unwrap();
    let marker = state
        .publish_object_publications_before_commit(stream, txid, &objects, &publications)
        .unwrap()
        .unwrap();
    let (stream, txid) = state.prepare_publication_for_test().unwrap();
    state.publish_commit_lp(stream, txid, marker).unwrap();

    let events = events.lock().unwrap().clone();
    let commit = events
        .iter()
        .position(|event| matches!(event, RecordingBackendEvent::MarkLogEntryCommitted(_)))
        .expect("commit LP");
    let last_append = events[..commit]
        .iter()
        .rposition(|event| matches!(event, RecordingBackendEvent::AppendLogEntry(_)))
        .expect("object publication entries");
    assert!(
        events[last_append..commit].contains(&RecordingBackendEvent::Fence),
        "object entries must be fenced before the commit bit: {events:?}"
    );
}

#[test]
fn shared_region_runtime_publication_failure_retires_log_segment() {
    use crate::runtime::transaction::persist::RecordingBackendEvent;

    clear_current_thread_transaction_for_test();

    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let (durable_log, events) = TxDurableLog::recording_backend_with_flush_log_failure_for_test();

    let first_stream_id = {
        let mut state = TransactionState::default();
        state.durable_log = durable_log;
        let transaction = state.begin_with_region_runtime(&runtime).unwrap();
        let (stream_id, _) = state.durable_publication_ids().unwrap();
        let txid = u32::try_from(transaction.as_raw()).unwrap();
        let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0042, 1, vec![1, 2, 3, 4]);

        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        assert_eq!((publication_stream, publication_txid), (stream_id, txid));
        let error = state
            .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("recording backend flush log failure"),
            "{error:?}"
        );
        state.clear_active().unwrap();
        stream_id
    };

    let events = events.lock().unwrap().clone();
    assert!(events.contains(&RecordingBackendEvent::AppendDataRecord(
        persist::DurableDataStream::TMemoryUndo
    )));
    assert!(events.contains(&RecordingBackendEvent::AppendLogEntry(
        crate::runtime::vm::TxLogEntryRole::TMemoryUndo
    )));
    assert!(events.contains(&RecordingBackendEvent::FlushLog));
    assert_eq!(runtime.thread_log_segment_count_for_test().unwrap(), 0);
    assert!(
        runtime
            .retired_log_segment_stream_ids_for_test()
            .unwrap()
            .contains(&first_stream_id)
    );

    let next_runtime = runtime.clone();
    let next = std::thread::spawn(move || {
        let stream_id = next_runtime
            .current_thread_log_segment_for_test()
            .unwrap()
            .stream_id();
        next_runtime
            .release_current_thread_log_segment_for_test()
            .unwrap();
        stream_id
    });
    let next_stream_id = next.join().unwrap();

    assert_ne!(next_stream_id, first_stream_id);
    assert_eq!(runtime.thread_log_segment_count_for_test().unwrap(), 0);
    assert_eq!(
        runtime.next_durable_stream_id_for_test().unwrap(),
        next_stream_id + 1
    );
    clear_current_thread_transaction_for_test();
}

#[test]
fn shared_region_runtime_commit_path_uses_transaction_id_in_tmemory_undo_tx_meta() {
    clear_current_thread_transaction_for_test();

    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "write")
                (i32.tstore (i32.const 0) (i32.const 42))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    store
        .transaction_create_file_backed_storage_for_test(tmemory_path, tx_log_path, 64)
        .unwrap();
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();

    // Capture the name this call will issue. Looking up a fresh thread lease
    // after commit no longer returns the released transaction's old name.
    let stream_id = runtime.next_durable_stream_id_for_test().unwrap();
    write.call(&mut store, ()).unwrap();
    let next_txid = runtime.allocate_transaction_id_for_test().unwrap();
    let txid = u32::try_from(next_txid.as_raw() - 1).unwrap();
    let entries = store
        .transaction_state()
        .durable_log_entries_for_test(stream_id);

    assert_eq!(entries.len(), 1);
    assert_ne!(stream_id, txid);
    assert_eq!(entries[0].tx_meta & 1, 1);
    assert_eq!(entries[0].tx_meta >> 1, txid);
    assert_eq!(
        entries[0].role().unwrap(),
        linear_memory_image_role()
    );

    clear_current_thread_transaction_for_test();
}

#[cfg(all(unix, has_virtual_memory))]
#[test]
fn linear_memory_commit_logs_only_touched_shared_file_backed_granules() {
    clear_current_thread_transaction_for_test();

    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let runtime =
        crate::runtime::transaction::TransactionRegionRuntime::create_file_backed_for_test(
            &tmemory_path,
            &tx_log_path,
            64,
        )
        .unwrap();
    let mut tmemory = crate::runtime::vm::TMemory::new(
        TransactionConfig::with_file_backed_tmemory_path(tmemory_path).unwrap(),
        1,
        Some(1),
    )
    .unwrap();

    let granule0_addr = 8usize;
    let granule1_addr = TMEMORY_GRANULE_SIZE + 8;
    let granule2_addr = TMEMORY_GRANULE_SIZE * 2 + 8;
    tmemory
        .commit_range(granule0_addr, &[0x10, 0x11, 0x12, 0x13])
        .unwrap();
    tmemory
        .commit_range(granule1_addr, &[0x20, 0x21, 0x22, 0x23])
        .unwrap();
    tmemory
        .commit_range(granule2_addr, &[0x30, 0x31, 0x32, 0x33])
        .unwrap();

    let mut state = TransactionState::default();
    let shared = runtime
        .shared_file_backed_storage()
        .unwrap()
        .expect("shared file-backed storage config");
    state.open_shared_file_backed_durable_log(&shared).unwrap();
    state.begin_with_region_runtime(&runtime).unwrap();
    state
        .stage_tmemory_write_for_test(
            0,
            0,
            u64::try_from(granule0_addr).unwrap(),
            &[0xa0, 0xa1, 0xa2, 0xa3],
            &tmemory,
        )
        .unwrap();
    state
        .stage_tmemory_write_for_test(
            0,
            0,
            u64::try_from(granule2_addr).unwrap(),
            &[0xc0, 0xc1, 0xc2, 0xc3],
            &tmemory,
        )
        .unwrap();

    let (stream_id, _) = state.durable_publication_ids().unwrap();
    assert!(state.commit_tmemory_for_test(&mut tmemory).unwrap());

    let entries = state.durable_log_entries_for_test(stream_id);
    assert_eq!(entries.len(), 2);
    assert!(
        entries.iter().all(|entry| {
            entry.role().unwrap() == linear_memory_image_role()
        })
    );
    let staged_granule = vec![0; TMEMORY_GRANULE_SIZE];
    let expected_undo_logical_ids = BTreeSet::from([
        tmemory
            .prepare_tmemory_undo_record(Some(0), 0, 0, &staged_granule)
            .unwrap()
            .logical_id,
        tmemory
            .prepare_tmemory_undo_record(Some(0), 0, 2, &staged_granule)
            .unwrap()
            .logical_id,
    ]);
    let undo_logical_ids = entries
        .iter()
        .map(|entry| entry.logical_id)
        .collect::<BTreeSet<_>>();
    assert_eq!(undo_logical_ids, expected_undo_logical_ids);

    assert_eq!(
        tmemory
            .read_committed(granule0_addr..granule0_addr + 4)
            .unwrap(),
        vec![0xa0, 0xa1, 0xa2, 0xa3]
    );
    assert_eq!(
        tmemory
            .read_committed(granule1_addr..granule1_addr + 4)
            .unwrap(),
        vec![0x20, 0x21, 0x22, 0x23]
    );
    assert_eq!(
        tmemory
            .read_committed(granule2_addr..granule2_addr + 4)
            .unwrap(),
        vec![0xc0, 0xc1, 0xc2, 0xc3]
    );

    state.clear_active().unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn shared_region_runtime_detects_cross_thread_write_conflict() {
    use crate::runtime::transaction::{GranuleId, TransactionId};
    use std::sync::mpsc;
    use std::thread;

    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let granule = GranuleId::TMemory {
        instance: None,
        memory_index: 0,
        granule_index: 7,
    };
    let (owned_tx, owned_rx) = mpsc::channel();
    let (attempted_tx, attempted_rx) = mpsc::channel();

    let first_runtime = runtime.clone();
    let first = thread::spawn(move || {
        first_runtime
            .acquire_granule_write_for_test(TransactionId::from_raw(1), granule, 0)
            .unwrap();
        owned_tx.send(()).unwrap();
        attempted_rx.recv().unwrap();
        first_runtime
            .release_transaction_for_test(TransactionId::from_raw(1))
            .unwrap();
    });

    owned_rx.recv().unwrap();
    let second_runtime = runtime.clone();
    let second = thread::spawn(move || {
        let result =
            second_runtime.acquire_granule_write_for_test(TransactionId::from_raw(2), granule, 0);
        attempted_tx.send(()).unwrap();
        if transaction_cc_is_ownerless_multiwriter() {
            result.is_ok()
        } else {
            // Wound-wait reports the younger requester's conflict as a wait.
            result.is_err()
                || matches!(
                    result,
                    Ok(super::concurrency::TransactionConflictAction::WouldWait(_))
                )
        }
    });

    assert!(second.join().unwrap());
    first.join().unwrap();
}

#[test]
fn shared_transaction_states_detect_cross_thread_write_conflict() {
    use crate::runtime::transaction::{GranuleId, TransactionState};
    use std::sync::mpsc;
    use std::thread;

    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let granule = GranuleId::TGlobal {
        volatile_owner: None,
        instance: Some(1),
        global_index: 7,
    };
    let (owned_tx, owned_rx) = mpsc::channel();
    let (attempted_tx, attempted_rx) = mpsc::channel();

    let first_runtime = runtime.clone();
    let first = thread::spawn(move || {
        let mut state = TransactionState::default();
        state.begin_with_region_runtime(&first_runtime).unwrap();
        state.acquire_granule_write(granule, 0).unwrap();
        owned_tx.send(()).unwrap();
        attempted_rx.recv().unwrap();
        state.abort().unwrap();
    });

    owned_rx.recv().unwrap();
    let second_runtime = runtime.clone();
    let second = thread::spawn(move || {
        let mut state = TransactionState::default();
        state.begin_with_region_runtime(&second_runtime).unwrap();
        let result = state.acquire_granule_write(granule, 0);
        attempted_tx.send(()).unwrap();
        if transaction_cc_is_ownerless_multiwriter() {
            if result.is_ok() {
                state.abort().unwrap();
                return true;
            }
            state.abort().unwrap();
            return false;
        }
        if result.is_err() {
            state.abort().unwrap();
            return true;
        }
        state.abort().unwrap();
        false
    });

    assert!(second.join().unwrap());
    first.join().unwrap();
}

#[test]
fn shared_region_runtime_disjoint_lock_acquisition_can_overlap_before_terminal_publication() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;

    clear_current_thread_transaction_for_test();

    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let metadata_held = Arc::new(Barrier::new(2));
    let disjoint_attempted = Arc::new(Barrier::new(2));
    let progress = Arc::new(AtomicUsize::new(0));

    let first_runtime = runtime.clone();
    let first_metadata_held = metadata_held.clone();
    let first_disjoint_attempted = disjoint_attempted.clone();
    let first_progress = progress.clone();
    let first = thread::spawn(move || {
        clear_current_thread_transaction_for_test();

        let mut state = TransactionState::default();
        state.begin_with_region_runtime(&first_runtime).unwrap();
        state
            .acquire_granule_write(global_granule_id(None, 0), 0)
            .unwrap();
        first_progress.store(1, Ordering::SeqCst);

        first_runtime
            .with_root_object_metadata_lock_for_test(|| {
                first_progress.store(2, Ordering::SeqCst);
                first_metadata_held.wait();
                first_disjoint_attempted.wait();
                assert_eq!(first_progress.load(Ordering::SeqCst), 4);
                Ok(())
            })
            .unwrap();

        state.abort().unwrap();
        clear_current_thread_transaction_for_test();
    });

    let second_runtime = runtime.clone();
    let second_metadata_held = metadata_held;
    let second_disjoint_attempted = disjoint_attempted;
    let second_progress = progress.clone();
    let second = thread::spawn(move || {
        clear_current_thread_transaction_for_test();

        second_metadata_held.wait();

        let mut state = TransactionState::default();
        state.begin_with_region_runtime(&second_runtime).unwrap();
        second_progress.store(3, Ordering::SeqCst);

        let transaction = state.active_transaction_required().unwrap();
        let action = second_runtime
            .try_acquire_granule_write_for_test(transaction, global_granule_id(None, 1), 0)
            .unwrap();
        assert_eq!(action.aborted_transaction(), None);
        second_progress.store(4, Ordering::SeqCst);

        second_disjoint_attempted.wait();
        state.clear_active().unwrap();
        clear_current_thread_transaction_for_test();
    });

    first.join().unwrap();
    second.join().unwrap();

    assert_eq!(progress.load(Ordering::SeqCst), 4);

    clear_current_thread_transaction_for_test();
}

#[test]
fn shared_region_runtime_disjoint_pre_lp_publications_can_overlap() {
    use crate::runtime::transaction::persist::RecordingBackendEvent;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;

    clear_current_thread_transaction_for_test();

    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let metadata_held = Arc::new(Barrier::new(2));
    let both_published_before_lp = Arc::new(Barrier::new(2));
    let pre_lp_publication_count = Arc::new(AtomicUsize::new(0));

    let first_runtime = runtime.clone();
    let first_metadata_held = metadata_held.clone();
    let first_both_published_before_lp = both_published_before_lp.clone();
    let first_pre_lp_publication_count = pre_lp_publication_count.clone();
    let first = thread::spawn(move || {
        clear_current_thread_transaction_for_test();

        let (durable_log, events) = TxDurableLog::recording_backend_for_test();
        let mut state = TransactionState::default();
        state.durable_log = durable_log;
        let transaction = state.begin_with_region_runtime(&first_runtime).unwrap();
        let granule = GranuleId::TMemory {
            instance: None,
            memory_index: 0,
            granule_index: 0,
        };
        state.acquire_granule_write(granule, 0).unwrap();
        let (stream_id, txid) = state.prepare_publication_for_test().unwrap();
        assert_eq!(txid, u32::try_from(transaction.as_raw()).unwrap());

        state.begin_terminal_commit().unwrap();
        let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0000, 1, vec![0x11; 8]);
        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        let marker = state
            .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
            .unwrap();

        {
            let events = events.lock().unwrap();
            assert!(events.contains(&RecordingBackendEvent::AppendDataRecord(
                persist::DurableDataStream::TMemoryUndo,
            )));
            assert!(events.contains(&RecordingBackendEvent::AppendLogEntry(
                crate::runtime::vm::TxLogEntryRole::TMemoryUndo,
            )));
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, RecordingBackendEvent::MarkLogEntryCommitted(_)))
            );
        }

        first_pre_lp_publication_count.fetch_add(1, Ordering::SeqCst);
        first_runtime
            .with_root_object_metadata_lock_for_test(|| {
                first_metadata_held.wait();
                first_both_published_before_lp.wait();
                assert_eq!(first_pre_lp_publication_count.load(Ordering::SeqCst), 2);
                Ok(())
            })
            .unwrap();

        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        state
            .publish_commit_lp(publication_stream, publication_txid, marker)
            .unwrap();
        let events = events.lock().unwrap().clone();
        assert!(
            events.contains(&RecordingBackendEvent::MarkLogEntryCommitted(
                crate::runtime::vm::TxLogEntryRole::TMemoryUndo,
            ))
        );
        state.complete_commit().unwrap();
        clear_current_thread_transaction_for_test();

        (stream_id, txid, events)
    });

    let second_runtime = runtime;
    let second_metadata_held = metadata_held;
    let second_both_published_before_lp = both_published_before_lp;
    let second_pre_lp_publication_count = pre_lp_publication_count;
    let second = thread::spawn(move || {
        clear_current_thread_transaction_for_test();

        second_metadata_held.wait();

        let (durable_log, events) = TxDurableLog::recording_backend_for_test();
        let mut state = TransactionState::default();
        state.durable_log = durable_log;
        let transaction = state.begin_with_region_runtime(&second_runtime).unwrap();
        let granule = GranuleId::TMemory {
            instance: None,
            memory_index: 0,
            granule_index: 1,
        };
        state.acquire_granule_write(granule, 0).unwrap();
        let (stream_id, txid) = state.prepare_publication_for_test().unwrap();
        assert_eq!(txid, u32::try_from(transaction.as_raw()).unwrap());

        state.begin_terminal_commit().unwrap();
        let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0001, 1, vec![0x22; 8]);
        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        let marker = state
            .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
            .unwrap();

        {
            let events = events.lock().unwrap();
            assert!(events.contains(&RecordingBackendEvent::AppendDataRecord(
                persist::DurableDataStream::TMemoryUndo,
            )));
            assert!(events.contains(&RecordingBackendEvent::AppendLogEntry(
                crate::runtime::vm::TxLogEntryRole::TMemoryUndo,
            )));
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, RecordingBackendEvent::MarkLogEntryCommitted(_)))
            );
        }

        second_pre_lp_publication_count.fetch_add(1, Ordering::SeqCst);
        second_both_published_before_lp.wait();
        assert_eq!(second_pre_lp_publication_count.load(Ordering::SeqCst), 2);

        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        state
            .publish_commit_lp(publication_stream, publication_txid, marker)
            .unwrap();
        let events = events.lock().unwrap().clone();
        assert!(
            events.contains(&RecordingBackendEvent::MarkLogEntryCommitted(
                crate::runtime::vm::TxLogEntryRole::TMemoryUndo,
            ))
        );
        state.complete_commit().unwrap();
        clear_current_thread_transaction_for_test();

        (stream_id, txid, events)
    });

    let (first_stream_id, first_txid, first_events) = first.join().unwrap();
    let (second_stream_id, second_txid, second_events) = second.join().unwrap();

    assert_ne!(first_stream_id, first_txid);
    assert_ne!(second_stream_id, second_txid);
    assert_ne!(first_stream_id, second_stream_id);
    assert_eq!(
        first_events
            .iter()
            .filter(|event| matches!(
                event,
                RecordingBackendEvent::MarkLogEntryCommitted(
                    crate::runtime::vm::TxLogEntryRole::TMemoryUndo
                )
            ))
            .count(),
        1
    );
    assert_eq!(
        second_events
            .iter()
            .filter(|event| matches!(
                event,
                RecordingBackendEvent::MarkLogEntryCommitted(
                    crate::runtime::vm::TxLogEntryRole::TMemoryUndo
                )
            ))
            .count(),
        1
    );

    clear_current_thread_transaction_for_test();
}

#[test]
fn current_version_for_granule_reports_poisoned_shared_lock_authority() {
    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    runtime.poison_lock_authority_for_test();

    let state = TransactionState {
        shared_region_runtime: Some(runtime),
        ..TransactionState::default()
    };

    let error = state
        .current_version_for_granule(global_granule_id(None, 0), 0)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("transaction lock authority lock poisoned"),
        "{error:?}"
    );
}

#[test]
fn shared_region_runtime_terminal_owner_cannot_be_preempted() {
    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let owner = TransactionId::from_raw(100_001);
    let older = TransactionId::from_raw(1);
    let granule = global_granule_id(None, 0);

    runtime
        .acquire_granule_write_for_test(owner, granule, 0)
        .unwrap();
    runtime.begin_terminal_commit_for_test(owner).unwrap();

    if transaction_cc_is_ownerless_multiwriter() {
        let action = runtime
            .acquire_granule_write_for_test(older, granule, 0)
            .unwrap();
        assert_eq!(
            action,
            super::concurrency::TransactionConflictAction::Continue
        );
    } else if super::concurrency::SELECTED_POLICY_WAITS {
        // Wait-die / wound-wait: an older requester waits for the committing
        // owner instead of wounding it.
        let action = runtime
            .acquire_granule_write_for_test(older, granule, 0)
            .unwrap();
        assert_eq!(
            action,
            super::concurrency::TransactionConflictAction::WouldWait(owner)
        );
    } else {
        let error = runtime
            .acquire_granule_write_for_test(older, granule, 0)
            .unwrap_err();
        assert!(
            error.to_string().contains("transaction write conflict"),
            "{error:?}"
        );
    }
    assert!(
        !runtime
            .take_conflict_aborted_transaction_for_test(owner)
            .unwrap()
    );
}

#[test]
fn shared_region_runtime_release_clears_terminal_marker() {
    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let mut state = TransactionState::default();
    let transaction = state.begin_with_region_runtime(&runtime).unwrap();
    state
        .acquire_granule_write(global_granule_id(None, 0), 0)
        .unwrap();
    runtime.begin_terminal_commit_for_test(transaction).unwrap();
    state.abort().unwrap();

    assert!(
        !runtime
            .transaction_is_terminal_commit_for_test(transaction)
            .unwrap()
    );
}

#[test]
fn shared_region_runtime_poisoned_clear_active_returns_error_without_panic() {
    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    runtime.poison_lock_authority_for_test();

    let transaction = TransactionId::from_raw(7);
    let mut state = TransactionState {
        active: Some(transaction),
        shared_region_runtime: Some(runtime),
        terminal_commit_active: true,
        ..TransactionState::default()
    };

    let error = state.clear_active().unwrap_err();
    assert!(error.to_string().contains("lock poisoned"), "{error:?}");
}

#[test]
fn shared_region_runtime_cleanup_failure_still_clears_local_state() {
    clear_current_thread_transaction_for_test();

    let runtime = crate::runtime::transaction::TransactionRegionRuntime::new_for_test();
    let mut state = TransactionState::default();

    let first = state.begin_with_region_runtime(&runtime).unwrap();
    state.stage_global(0, GlobalSnapshot::I32(1)).unwrap();
    runtime.fail_release_transaction_once_for_test();

    let error = state.clear_active().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("injected release transaction failure"),
        "{error:?}"
    );
    assert_eq!(state.active_transaction(), None);
    assert_eq!(current_thread_transaction_for_test(), None);

    let second = state.begin_with_region_runtime(&runtime).unwrap();
    assert_ne!(second, first);
    assert_eq!(current_thread_transaction_for_test(), Some(second));
    assert!(state.staged_records().unwrap().is_empty());

    state.abort().unwrap();
    assert_eq!(current_thread_transaction_for_test(), None);
    clear_current_thread_transaction_for_test();
}

#[test]
fn mock_transaction_store_commits_to_tmemory() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "write")
                (i32.tstore (i32.const 0) (i32.const 42)))
              (tfunc (export "read") (result i32)
                (i32.tload (i32.const 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    write.call(&mut store, ()).unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 42);
}

#[test]
fn mock_transaction_store8_commits_to_tmemory() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "write")
                (i32.tstore8 (i32.const 8) (i32.const 0xab)))
              (tfunc (export "read") (result i32)
                (i32.tload8_u (i32.const 8))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    write.call(&mut store, ()).unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 0xab);
}

#[test]
fn mock_transaction_simd_store_commits_to_tmemory() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "write")
                (i32.const 0)
                (v128.const i32x4 287454020 1432778632 16909060 84281096)
                (v128.tstore))
              (tfunc (export "read_lane0") (result i32)
                (i32.const 0)
                (v128.tload)
                (i32x4.extract_lane 0)))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let read_lane0 = instance
        .get_typed_func::<(), i32>(&mut store, "read_lane0")
        .unwrap();

    write.call(&mut store, ()).unwrap();

    assert_eq!(read_lane0.call(&mut store, ()).unwrap(), 287454020);
}

#[test]
fn mock_transaction_simd_lane_store_commits_to_tmemory() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "write_lane")
                (i32.const 0)
                (v128.const i32x4 287454020 1432778632 16909060 84281096)
                (v128.tstore32_lane 1))
              (tfunc (export "read") (result i32)
                (i32.tload (i32.const 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write_lane = instance
        .get_typed_func::<(), ()>(&mut store, "write_lane")
        .unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    write_lane.call(&mut store, ()).unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 1432778632);
}

#[test]
fn mock_transaction_tfunc_store_commits_on_return() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "write")
                (i32.tstore (i32.const 0) (i32.const 42)))
              (tfunc (export "read") (result i32)
                (i32.tload (i32.const 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    write.call(&mut store, ()).unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 42);
}

#[test]
fn mock_transaction_nested_tfunc_reuses_active_transaction_until_outer_return() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc $inner
                (i32.tstore (i32.const 0) (i32.const 1)))
              (func (export "outer_fail")
                (tblock
                  ((tcall $inner)
                   (i32.tstore (i32.const 0) (i32.const 2))
                   (tfail (i32.const 0)))
                  (else (drop))))
              (tfunc (export "read") (result i32)
                (i32.tload (i32.const 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let outer_fail = instance
        .get_typed_func::<(), ()>(&mut store, "outer_fail")
        .unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    outer_fail.call(&mut store, ()).unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 0);
}

#[test]
fn mock_transaction_fail_discards_memory_write() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (func (export "write_fail")
                (tblock
                  ((i32.tstore (i32.const 0) (i32.const 42))
                   (tfail (i32.const 0)))
                  (else (drop))))
              (tfunc (export "read") (result i32)
                (i32.tload (i32.const 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write_fail = instance
        .get_typed_func::<(), ()>(&mut store, "write_fail")
        .unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    write_fail.call(&mut store, ()).unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 0);
}

transaction_global_test! {
fn mock_transaction_global_i32_set_commits_to_backing_global(transaction_test_module) {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tglobal $g (mut i32) (i32.const 0))
              (tfunc (export "write")
                (tglobal.set $g (i32.const 42)))
              (tfunc (export "read") (result i32)
                (tglobal.get $g)))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    write.call(&mut store, ()).unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 42);
}
}

transaction_global_test! {
fn mock_transaction_global_i64_fail_discards_staged_write(transaction_test_module) {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tglobal $g (export "g") (mut i64) (i64.const 7))
              (func (export "write_fail")
                (tblock
                  ((tglobal.set $g (i64.const 99))
                   (tfail (i32.const 0)))
                  (else (drop))))
              (tfunc (export "read") (result i64)
                (tglobal.get $g)))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write_fail = instance
        .get_typed_func::<(), ()>(&mut store, "write_fail")
        .unwrap();
    let read = instance
        .get_typed_func::<(), i64>(&mut store, "read")
        .unwrap();

    let global = instance.get_transactional_global(&mut store, "g").unwrap();
    assert!(matches!(global.get(&mut store), crate::Val::I64(7)));
    assert_eq!(read.call(&mut store, ()).unwrap(), 7);
    write_fail.call(&mut store, ()).unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 7);
}
}

transaction_global_test! {
fn mock_transaction_global_get_observes_staged_i32_write(transaction_test_module) {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tglobal $g (mut i32) (i32.const 1))
              (tfunc (export "write_read") (result i32)
                (tglobal.set $g (i32.const 77))
                (tglobal.get $g)))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write_read = instance
        .get_typed_func::<(), i32>(&mut store, "write_read")
        .unwrap();

    assert_eq!(write_read.call(&mut store, ()).unwrap(), 77);
}
}

transaction_global_test! {
fn mock_transaction_global_imported_tglobal_commits_to_backing_global(transaction_test_module) {
    let engine = crate::Engine::default();
    let provider = transaction_test_module(
        &engine,
        r#"
            (module
              (tglobal $g (export "g") (mut i32) (i32.const 5))
              (tfunc (export "read") (result i32)
                (tglobal.get $g)))
            "#,
    );
    let consumer = transaction_test_module(
        &engine,
        r#"
            (module
              (import "env" "g" (tglobal $g (mut i32)))
              (tfunc (export "write")
                (tglobal.set $g (i32.const 11))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let provider = crate::Instance::new(&mut store, &provider, &[]).unwrap();
    let global = provider.get_transactional_global(&mut store, "g").unwrap();
    let consumer = crate::Instance::new(&mut store, &consumer, &[global.into()]).unwrap();
    let write = consumer
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let read = provider
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    write.call(&mut store, ()).unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 11);
}
}

transaction_global_test! {
fn mock_transaction_global_aliases_share_staged_identity(transaction_test_module) {
    let engine = crate::Engine::default();
    let provider = transaction_test_module(
        &engine,
        r#"
            (module
              (tglobal $g (export "g") (mut i32) (i32.const 5))
              (tfunc (export "read") (result i32)
                (tglobal.get $g)))
            "#,
    );
    let consumer = transaction_test_module(
        &engine,
        r#"
            (module
              (import "env" "a" (tglobal $a (mut i32)))
              (import "env" "b" (tglobal $b (mut i32)))
              (tfunc (export "write_then_read_alias") (result i32)
                (tglobal.set $a (i32.const 11))
                (tglobal.get $b)))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let provider = crate::Instance::new(&mut store, &provider, &[]).unwrap();
    let global = provider.get_transactional_global(&mut store, "g").unwrap();
    let consumer =
        crate::Instance::new(&mut store, &consumer, &[global.into(), global.into()]).unwrap();
    let write_then_read_alias = consumer
        .get_typed_func::<(), i32>(&mut store, "write_then_read_alias")
        .unwrap();
    let read = provider
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    assert_eq!(write_then_read_alias.call(&mut store, ()).unwrap(), 11);
    assert_eq!(read.call(&mut store, ()).unwrap(), 11);
}
}

transaction_global_test! {
fn mock_transaction_global_float_sets_commit_bitwise(transaction_test_module) {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tglobal $f32 (mut f32) (f32.const 0))
              (tglobal $f64 (mut f64) (f64.const 0))
              (tfunc (export "write")
                (tglobal.set $f32 (f32.const -13.5))
                (tglobal.set $f64 (f64.const 42.25)))
              (tfunc (export "read_f32_bits") (result i32)
                (i32.reinterpret_f32 (tglobal.get $f32)))
              (tfunc (export "read_f64_bits") (result i64)
                (i64.reinterpret_f64 (tglobal.get $f64))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let read_f32_bits = instance
        .get_typed_func::<(), i32>(&mut store, "read_f32_bits")
        .unwrap();
    let read_f64_bits = instance
        .get_typed_func::<(), i64>(&mut store, "read_f64_bits")
        .unwrap();

    write.call(&mut store, ()).unwrap();

    assert_eq!(
        read_f32_bits.call(&mut store, ()).unwrap() as u32,
        (-13.5f32).to_bits()
    );
    assert_eq!(
        read_f64_bits.call(&mut store, ()).unwrap() as u64,
        42.25f64.to_bits()
    );
}
}

transaction_global_test! {
fn mock_transaction_global_v128_get_reads_defined_global(transaction_test_module) {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tglobal $g (mut v128) (v128.const i32x4 287454020 1432778632 16909060 84281096))
              (tfunc (export "read_lane1") (result i32)
                (tglobal.get $g)
                (i32x4.extract_lane 1)))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let read_lane1 = instance
        .get_typed_func::<(), i32>(&mut store, "read_lane1")
        .unwrap();

    assert_eq!(read_lane1.call(&mut store, ()).unwrap(), 1432778632);
}
}

transaction_global_test! {
fn mock_transaction_global_v128_set_commits_bitwise(transaction_test_module) {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tglobal $g (mut v128) (v128.const i32x4 0 0 0 0))
              (tfunc (export "write")
                (tglobal.set $g (v128.const i32x4 287454020 1432778632 16909060 84281096)))
              (tfunc (export "read_lane2") (result i32)
                (tglobal.get $g)
                (i32x4.extract_lane 2)))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let read_lane2 = instance
        .get_typed_func::<(), i32>(&mut store, "read_lane2")
        .unwrap();

    write.call(&mut store, ()).unwrap();

    assert_eq!(read_lane2.call(&mut store, ()).unwrap(), 16909060);
}
}

#[test]
fn mock_transaction_plain_func_memory_size_is_rejected() {
    let engine = crate::Engine::default();
    let error = crate::Module::new(
        &engine,
        wat::parse_str(
            r#"
            (module
              (tmemory 2)
              (func (export "size") (result i32)
                (tmemory.size)))
            "#,
        )
        .unwrap(),
    )
    .unwrap_err();
    assert!(
        format!("{error:?}").contains("only permitted in a transaction context"),
        "{error:?}"
    );
}

#[test]
fn mock_transaction_tfunc_size_and_grow_commit_against_tmemory() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 0 1)
              (tfunc (export "size") (result i32)
                (tmemory.size))
              (tfunc (export "grow") (param i32) (result i32)
                (tmemory.grow (local.get 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let size = instance
        .get_typed_func::<(), i32>(&mut store, "size")
        .unwrap();
    let grow = instance
        .get_typed_func::<i32, i32>(&mut store, "grow")
        .unwrap();

    assert_eq!(size.call(&mut store, ()).unwrap(), 0);
    assert_eq!(grow.call(&mut store, 1).unwrap(), 0);
    assert_eq!(size.call(&mut store, ()).unwrap(), 1);
}

#[test]
fn mock_transaction_ttable_funcref_paths_hit_runtime_libcalls() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (ttable $t 1 funcref)
              (elem declare func $target)
              (func $target)
              (tfunc (export "size") (result i32)
                (ttable.size $t))
              (tfunc (export "grow") (result i32)
                (ref.null func)
                (i32.const 2)
                (ttable.grow $t))
              (tfunc (export "is_null") (result i32)
                (i32.const 0)
                (ttable.get $t)
                (ref.is_null))
              (tfunc (export "set")
                (i32.const 0)
                (ref.func $target)
                (ttable.set $t)))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let size = instance
        .get_typed_func::<(), i32>(&mut store, "size")
        .unwrap();
    let grow = instance
        .get_typed_func::<(), i32>(&mut store, "grow")
        .unwrap();
    let is_null = instance
        .get_typed_func::<(), i32>(&mut store, "is_null")
        .unwrap();
    let set = instance
        .get_typed_func::<(), ()>(&mut store, "set")
        .unwrap();

    assert_eq!(size.call(&mut store, ()).unwrap(), 1);
    assert_eq!(is_null.call(&mut store, ()).unwrap(), 1);
    set.call(&mut store, ()).unwrap();
    assert_eq!(is_null.call(&mut store, ()).unwrap(), 0);
    assert_eq!(grow.call(&mut store, ()).unwrap(), 1);
    assert_eq!(size.call(&mut store, ()).unwrap(), 3);
}

#[test]
fn transaction_ttable_set_is_private_until_commit() {
    use crate::{Caller, Func, Linker, Val};
    use core::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "host" "observe" (tfunc $observe))
              (ttable $t (export "t") 1 funcref)
              (elem declare func $target)
              (func $target)
              (tfunc (export "set_then_observe")
                (i32.const 0)
                (ref.func $target)
                (ttable.set $t)
                (tcall $observe)))
            "#,
    );
    let mut linker = Linker::new(&engine);
    let mut store = crate::Store::new(&engine, ());
    let observed_committed_null = Arc::new(AtomicBool::new(false));
    let observed = Arc::clone(&observed_committed_null);
    let observe = Func::wrap(&mut store, move |mut caller: Caller<'_, ()>| {
        let table = caller
            .get_export("t")
            .and_then(|export| export.into_transactional_table())
            .expect("exported ttable");
        let value = table.get(&mut caller, 0).expect("table element");
        observed.store(matches!(value, Val::FuncRef(None)), Ordering::SeqCst);
    });
    linker
        .define(&mut store, "host", "observe", observe)
        .unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    let table = instance.get_transactional_table(&mut store, "t").unwrap();
    let set_then_observe = instance
        .get_typed_func::<(), ()>(&mut store, "set_then_observe")
        .unwrap();

    assert!(matches!(
        table.get(&mut store, 0).unwrap(),
        Val::FuncRef(None)
    ));
    set_then_observe.call(&mut store, ()).unwrap();
    assert!(observed_committed_null.load(Ordering::SeqCst));
    assert!(matches!(
        table.get(&mut store, 0).unwrap(),
        Val::FuncRef(Some(_))
    ));
}

#[test]
fn transaction_ttable_grow_new_region_uses_staged_overlay() {
    use crate::Val;

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (ttable $t (export "t") 1 3 funcref)
              (elem declare func $target)
              (func $target)
              (tfunc (export "grow_get_set_new") (result i32)
                (ref.null func)
                (i32.const 1)
                (ttable.grow $t)
                (drop)
                (i32.const 1)
                (ttable.get $t)
                (ref.is_null)
                (i32.const 1)
                (ref.func $target)
                (ttable.set $t)))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let table = instance.get_transactional_table(&mut store, "t").unwrap();
    let grow_get_set_new = instance
        .get_typed_func::<(), i32>(&mut store, "grow_get_set_new")
        .unwrap();

    assert_eq!(table.size(&mut store), 1);
    assert_eq!(grow_get_set_new.call(&mut store, ()).unwrap(), 1);
    assert_eq!(table.size(&mut store), 2);
    assert!(matches!(
        table.get(&mut store, 1).unwrap(),
        Val::FuncRef(Some(_))
    ));
}

#[test]
fn transaction_ttable_grow_is_private_until_commit() {
    use crate::{Caller, Func, Linker, Val};
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "host" "observe" (tfunc $observe))
              (ttable $t (export "t") 1 3 funcref)
              (elem declare func $target)
              (func $target)
              (tfunc (export "grow_then_observe")
                (ref.null func)
                (i32.const 1)
                (ttable.grow $t)
                (drop)
                (i32.const 1)
                (ttable.get $t)
                (drop)
                (i32.const 1)
                (ref.func $target)
                (ttable.set $t)
                (tcall $observe)))
            "#,
    );
    let mut linker = Linker::new(&engine);
    let mut store = crate::Store::new(&engine, ());
    let observed_size = Arc::new(AtomicU64::new(u64::MAX));
    let observed_new_slot_absent = Arc::new(AtomicBool::new(false));
    let observed_size_for_host = Arc::clone(&observed_size);
    let observed_slot_for_host = Arc::clone(&observed_new_slot_absent);
    let observe = Func::wrap(&mut store, move |mut caller: Caller<'_, ()>| {
        let table = caller
            .get_export("t")
            .and_then(|export| export.into_transactional_table())
            .expect("exported ttable");
        observed_size_for_host.store(table.size(&mut caller), Ordering::SeqCst);
        observed_slot_for_host.store(table.get(&mut caller, 1).is_none(), Ordering::SeqCst);
    });
    linker
        .define(&mut store, "host", "observe", observe)
        .unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    let table = instance.get_transactional_table(&mut store, "t").unwrap();
    let grow_then_observe = instance
        .get_typed_func::<(), ()>(&mut store, "grow_then_observe")
        .unwrap();

    assert_eq!(table.size(&mut store), 1);
    grow_then_observe.call(&mut store, ()).unwrap();
    assert_eq!(observed_size.load(Ordering::SeqCst), 1);
    assert!(observed_new_slot_absent.load(Ordering::SeqCst));
    assert_eq!(table.size(&mut store), 2);
    assert!(matches!(
        table.get(&mut store, 1).unwrap(),
        Val::FuncRef(Some(_))
    ));
}

#[test]
fn mock_transaction_ttable_bulk_funcref_paths_hit_runtime_libcalls() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (ttable $t 4 funcref)
              (telem $e func $target)
              (func $target)
              (tfunc (export "is_null") (param i32) (result i32)
                (local.get 0)
                (ttable.get $t)
                (ref.is_null))
              (tfunc (export "fill")
                (i32.const 0)
                (ref.func $target)
                (i32.const 1)
                (ttable.fill $t))
              (tfunc (export "copy")
                (i32.const 1)
                (i32.const 0)
                (i32.const 1)
                (ttable.copy $t $t))
              (tfunc (export "init")
                (i32.const 2)
                (i32.const 0)
                (i32.const 1)
                (ttable.init $t $e)))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let is_null = instance
        .get_typed_func::<i32, i32>(&mut store, "is_null")
        .unwrap();
    let fill = instance
        .get_typed_func::<(), ()>(&mut store, "fill")
        .unwrap();
    let copy = instance
        .get_typed_func::<(), ()>(&mut store, "copy")
        .unwrap();
    let init = instance
        .get_typed_func::<(), ()>(&mut store, "init")
        .unwrap();

    assert_eq!(is_null.call(&mut store, 0).unwrap(), 1);
    assert_eq!(is_null.call(&mut store, 1).unwrap(), 1);
    assert_eq!(is_null.call(&mut store, 2).unwrap(), 1);
    fill.call(&mut store, ()).unwrap();
    assert_eq!(is_null.call(&mut store, 0).unwrap(), 0);
    copy.call(&mut store, ()).unwrap();
    assert_eq!(is_null.call(&mut store, 1).unwrap(), 0);
    init.call(&mut store, ()).unwrap();
    assert_eq!(is_null.call(&mut store, 2).unwrap(), 0);
}

#[test]
fn module_compilation_rejects_transaction_table_get_on_ordinary_table() {
    let error = wat::parse_str(
        "(module (table $t 1 funcref) (tfunc (result i32) (ref.is_null (ttable.get $t (i32.const 0)))))",
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("unknown ttable"), "{error}");
}

#[test]
fn mock_transaction_static_tdata_initializes_tmemory_sidecar() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tdata (i32.const 0) "abcdefgh")
              (tfunc (export "read") (result i64)
                (i64.tload (i32.const 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let read = instance
        .get_typed_func::<(), i64>(&mut store, "read")
        .unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 0x6867_6665_6463_6261);
}

transaction_global_test! {
fn native_ordinary_and_transactional_index_zero_initialize_independently(transaction_test_module) {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (memory $memory 1)
              (tmemory $tmemory 1)
              (global $global i32 (i32.const 11))
              (tglobal $tglobal i32 (i32.const 22))
              (func $ordinary-target)
              (func $transaction-target)
              (table $table 1 funcref)
              (ttable $ttable 1 funcref)
              (elem (table $table) (i32.const 0) func $ordinary-target)
              (telem (ttable $ttable) (i32.const 0) func $transaction-target)
              (data (memory $memory) (i32.const 0) "ORD!")
              (tdata (tmemory $tmemory) (i32.const 0) "TXN!")
              (func (export "read-ordinary") (result i32 i32 i32)
                (i32.load $memory (i32.const 0))
                (global.get $global)
                (ref.is_null (table.get $table (i32.const 0))))
              (tfunc (export "read-transactional") (result i32 i32 i32)
                (i32.tload $tmemory (i32.const 0))
                (tglobal.get $tglobal)
                (ref.is_null (ttable.get $ttable (i32.const 0)))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();

    assert_eq!(
        instance
            .get_typed_func::<(), (i32, i32, i32)>(&mut store, "read-ordinary")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        (i32::from_le_bytes(*b"ORD!"), 11, 0),
    );
    assert_eq!(
        instance
            .get_typed_func::<(), (i32, i32, i32)>(&mut store, "read-transactional")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        (i32::from_le_bytes(*b"TXN!"), 22, 0),
    );
}
}

#[test]
fn native_transactional_call_ref_invokes_typed_transaction_function() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $sig (tfunc (param i32) (result i32)))
              (telem declare tfunc $square)
              (tfunc $square (type $sig)
                (i32.mul (local.get 0) (local.get 0)))
              (tfunc (export "call") (param i32) (result i32)
                (tcall_ref $sig (local.get 0) (tref.tfunc $square))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let call = instance
        .get_typed_func::<i32, i32>(&mut store, "call")
        .unwrap();

    assert_eq!(call.call(&mut store, 9).unwrap(), 81);
}

#[test]
fn native_transactional_return_call_ref_transfers_tail_ownership() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $sig (tfunc (param i32) (result i32)))
              (telem declare tfunc $square)
              (tfunc $square (type $sig)
                (i32.mul (local.get 0) (local.get 0)))
              (tfunc (export "tail") (param i32) (result i32)
                (return_tcall_ref $sig (local.get 0) (tref.tfunc $square))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let tail = instance
        .get_typed_func::<i32, i32>(&mut store, "tail")
        .unwrap();

    assert_eq!(tail.call(&mut store, 9).unwrap(), 81);
    assert_eq!(current_thread_transaction_for_test(), None);
}

#[test]
fn native_transactional_br_on_null_branches_on_transaction_reference() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $sig (tfunc (result i32)))
              (telem declare tfunc $seven)
              (tfunc $seven (type $sig) (i32.const 7))
              (tfunc $choose (param $callee (tref null $sig)) (result i32)
                (block $null
                  (return (tcall_ref $sig (br_on_tnull $null (local.get $callee)))))
                (i32.const -1))
              (tfunc (export "nonnull") (result i32)
                (tcall $choose (tref.tfunc $seven)))
              (tfunc (export "null") (result i32)
                (tcall $choose (tref.null $sig))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();

    for (name, expected) in [("nonnull", 7), ("null", -1)] {
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, name)
                .unwrap()
                .call(&mut store, ())
                .unwrap(),
            expected,
        );
    }
}

#[test]
fn native_transactional_br_on_non_null_branches_on_transaction_reference() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $sig (tfunc (result i32)))
              (telem declare tfunc $seven)
              (tfunc $seven (type $sig) (i32.const 7))
              (tfunc $choose (param $callee (tref null $sig)) (result i32)
                (block $nonnull (result (tref $sig))
                  (br_on_tnon_null $nonnull (local.get $callee))
                  (return (i32.const -1)))
                (tcall_ref $sig))
              (tfunc (export "nonnull") (result i32)
                (tcall $choose (tref.tfunc $seven)))
              (tfunc (export "null") (result i32)
                (tcall $choose (tref.null $sig))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();

    for (name, expected) in [("nonnull", 7), ("null", -1)] {
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, name)
                .unwrap()
                .call(&mut store, ())
                .unwrap(),
            expected,
        );
    }
}

#[test]
fn native_transactional_ref_eq_compares_transaction_reference_identity() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tfunc (export "equal") (result i32)
                (tref.eq (tref.ti31 (i32.const 7)) (tref.ti31 (i32.const 7))))
              (tfunc (export "different") (result i32)
                (tref.eq (tref.ti31 (i32.const 7)) (tref.ti31 (i32.const 8)))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();

    for (name, expected) in [("equal", 1), ("different", 0)] {
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, name)
                .unwrap()
                .call(&mut store, ())
                .unwrap(),
            expected,
        );
    }
}

#[test]
fn native_ttable_init_reports_standard_table_trap_for_dropped_telem() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (ttable 1 tfuncref)
              (telem $active (i32.const 0) tfunc $f)
              (tfunc $f)
              (tfunc (export "init")
                (ttable.init $active
                  (i32.const 0) (i32.const 0) (i32.const 1))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let init = instance
        .get_typed_func::<(), ()>(&mut store, "init")
        .unwrap();

    let error = format!("{:?}", init.call(&mut store, ()).unwrap_err());
    assert!(error.contains("out of bounds table access"), "{error}");
}

#[test]
fn native_telem_drop_discards_transactional_element_segment() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (ttable 1 tfuncref)
              (telem $passive tfunc $f)
              (tfunc $f)
              (tfunc (export "drop") (telem.drop $passive)))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let drop = instance
        .get_typed_func::<(), ()>(&mut store, "drop")
        .unwrap();

    drop.call(&mut store, ()).unwrap();
    drop.call(&mut store, ()).unwrap();
}

#[test]
fn transaction_tdata_drop_rolls_back_on_tfail() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tdata $d "A")
              (func (export "drop_fail")
                (tblock
                  ((tdata.drop $d)
                   (tfail (i32.const 0)))
                  (else (drop))))
              (tfunc (export "init_and_read") (result i32)
                (tmemory.init $d
                  (i32.const 0) (i32.const 0) (i32.const 1))
                (i32.tload8_u (i32.const 0))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let drop_fail = instance
        .get_typed_func::<(), ()>(&mut store, "drop_fail")
        .unwrap();
    let init_and_read = instance
        .get_typed_func::<(), i32>(&mut store, "init_and_read")
        .unwrap();

    drop_fail.call(&mut store, ()).unwrap();
    assert_eq!(init_and_read.call(&mut store, ()).unwrap(), i32::from(b'A'));
}

#[test]
fn transaction_telem_drop_rolls_back_on_tfail() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field i32)))
              (type $a (tarray (tref $s)))
              (telem $e (tref $s) (tstruct.new $s (i32.const 37)))
              (func (export "drop_fail")
                (tblock
                  ((telem.drop $e)
                   (tfail (i32.const 0)))
                  (else (drop))))
              (tfunc (export "read") (result i32)
                (local $a (tref $a))
                (local.set $a
                  (tarray.new_elem $a $e (i32.const 0) (i32.const 1)))
                (tstruct.get $s 0
                  (tref.cast_read
                    (tarray.get $a
                      (tref.cast_read (local.get $a))
                      (i32.const 0))))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let drop_fail = instance
        .get_typed_func::<(), ()>(&mut store, "drop_fail")
        .unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    drop_fail.call(&mut store, ()).unwrap();
    assert_eq!(read.call(&mut store, ()).unwrap(), 37);
}

#[test]
fn transaction_tdata_drop_visibility_follows_abort_and_commit() {
    clear_current_thread_transaction_for_test();
    let mut state = TransactionState::default();
    let owner = Some(InstanceId::from_u32(7));

    state.begin().unwrap();
    assert!(!state.acquire_tdata_read_owned(owner, 3).unwrap());
    assert!(state.stage_tdata_drop_owned(owner, 3).unwrap());
    assert!(state.acquire_tdata_read_owned(owner, 3).unwrap());
    state.abort().unwrap();

    state.begin().unwrap();
    assert!(!state.acquire_tdata_read_owned(owner, 3).unwrap());
    assert!(state.stage_tdata_drop_owned(owner, 3).unwrap());
    state.complete_commit().unwrap();

    state.begin().unwrap();
    assert!(state.acquire_tdata_read_owned(owner, 3).unwrap());
    state.abort().unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn transaction_telem_drop_visibility_follows_abort_and_commit() {
    clear_current_thread_transaction_for_test();
    let mut state = TransactionState::default();
    let owner = Some(InstanceId::from_u32(8));

    state.begin().unwrap();
    assert!(!state.acquire_telem_read_owned(owner, 4).unwrap());
    assert!(state.stage_telem_drop_owned(owner, 4).unwrap());
    assert!(state.acquire_telem_read_owned(owner, 4).unwrap());
    state.abort().unwrap();

    state.begin().unwrap();
    assert!(!state.acquire_telem_read_owned(owner, 4).unwrap());
    assert!(state.stage_telem_drop_owned(owner, 4).unwrap());
    state.complete_commit().unwrap();

    state.begin().unwrap();
    assert!(state.acquire_telem_read_owned(owner, 4).unwrap());
    state.abort().unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn native_indirect_calls_keep_ordinary_and_transactional_table_zero_distinct() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $ordinary-sig (func (result i32)))
              (type $transaction-sig (tfunc (result i32)))
              (tmemory 1)
              (func $ordinary-target (type $ordinary-sig) (i32.const 11))
              (tfunc $transaction-target (type $transaction-sig)
                (i32.tstore (i32.const 0) (i32.const 22))
                (i32.tload (i32.const 0)))
              (table $ordinary-table 1 funcref)
              (ttable $transaction-table 1 tfuncref)
              (table $prestart-table 1 tfuncref)
              (elem (table $ordinary-table) (i32.const 0) func $ordinary-target)
              (telem (ttable $transaction-table) (i32.const 0)
                tfuncref (tref.tfunc $transaction-target))
              (elem (table $prestart-table) (i32.const 0)
                tfuncref (tref.tfunc $transaction-target))
              (func (export "ordinary") (result i32)
                (i32.const 0)
                (call_indirect $ordinary-table (type $ordinary-sig)))
              (tfunc (export "transactional") (result i32)
                (i32.const 0)
                (tcall_indirect $transaction-table (type $transaction-sig)))
              (func (export "prestart") (result i32)
                (i32.const 0)
                (tcall_indirect flags=0 $prestart-table (type $transaction-sig)))
              (func (export "prestart-transaction-table") (result i32)
                (i32.const 0)
                (tcall_indirect $transaction-table (type $transaction-sig)))
              (func (export "prestart-direct") (result i32)
                (tcall $transaction-target))
              (tfunc (export "transactional-tail") (result i32)
                (i32.const 0)
                (return_tcall_indirect $transaction-table (type $transaction-sig)))
              (func (export "prestart-tail") (result i32)
                (i32.const 0)
                (return_tcall_indirect flags=0 $prestart-table (type $transaction-sig)))
              (func (export "prestart-transaction-table-tail") (result i32)
                (i32.const 0)
                (return_tcall_indirect $transaction-table (type $transaction-sig)))
              (tfunc (export "transactional-direct-tail") (result i32)
                (return_tcall $transaction-target)))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();

    for (name, expected) in [
        ("ordinary", 11),
        ("transactional", 22),
        ("prestart", 22),
        ("prestart-transaction-table", 22),
        ("prestart-direct", 22),
        ("transactional-tail", 22),
        ("prestart-tail", 22),
        ("prestart-transaction-table-tail", 22),
        ("transactional-direct-tail", 22),
    ] {
        let function = instance
            .get_typed_func::<(), i32>(&mut store, name)
            .unwrap();
        assert_eq!(function.call(&mut store, ()).unwrap(), expected, "{name}");
        assert_eq!(current_thread_transaction_for_test(), None, "{name}");
    }
}

#[test]
fn native_return_tcall_eliminates_transactional_call_frames() {
    let mut config = crate::Config::new();
    config.max_wasm_stack(32 * 1024);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $sig (tfunc (param i32) (result i32)))
              (tfunc $recur (type $sig)
                (local.get 0)
                (i32.eqz)
                (if (result i32)
                  (then (i32.const 0))
                  (else
                    (local.get 0)
                    (i32.const 1)
                    (i32.sub)
                    (return_tcall $recur))))
              (tfunc (export "recur") (param i32) (result i32)
                (local.get 0)
                (return_tcall $recur)))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let recur = instance
        .get_typed_func::<i32, i32>(&mut store, "recur")
        .unwrap();

    assert_eq!(recur.call(&mut store, 10_000).unwrap(), 0);
    assert_eq!(current_thread_transaction_for_test(), None);
}

#[test]
fn native_return_tcall_indirect_eliminates_transactional_call_frames() {
    let mut config = crate::Config::new();
    config.max_wasm_stack(32 * 1024);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $sig (tfunc (param i32) (result i32)))
              (ttable $table 1 tfuncref)
              (tfunc $recur (type $sig)
                (local.get 0)
                (i32.eqz)
                (if (result i32)
                  (then (i32.const 0))
                  (else
                    (local.get 0)
                    (i32.const 1)
                    (i32.sub)
                    (i32.const 0)
                    (return_tcall_indirect $table (type $sig)))))
              (telem (ttable $table) (i32.const 0)
                tfuncref (tref.tfunc $recur))
              (tfunc (export "recur") (param i32) (result i32)
                (local.get 0)
                (i32.const 0)
                (return_tcall_indirect $table (type $sig))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let recur = instance
        .get_typed_func::<i32, i32>(&mut store, "recur")
        .unwrap();

    assert_eq!(recur.call(&mut store, 10_000).unwrap(), 0);
    assert_eq!(current_thread_transaction_for_test(), None);
}

#[test]
fn native_return_tcall_preserves_transaction_owner_across_tail_transfer() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc $abort-tail
                (i32.tstore offset=4 (i32.const 0) (i32.const 2))
                (unreachable))
              (tfunc (export "abort")
                (i32.tstore (i32.const 0) (i32.const 1))
                (return_tcall $abort-tail))
              (tfunc $success-tail
                (i32.tstore offset=4 (i32.const 0) (i32.const 4)))
              (tfunc (export "success")
                (i32.tstore (i32.const 0) (i32.const 3))
                (return_tcall $success-tail))
              (tfunc (export "read-first") (result i32)
                (i32.tload (i32.const 0)))
              (tfunc (export "read-second") (result i32)
                (i32.tload offset=4 (i32.const 0))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let abort = instance
        .get_typed_func::<(), ()>(&mut store, "abort")
        .unwrap();
    let success = instance
        .get_typed_func::<(), ()>(&mut store, "success")
        .unwrap();
    let read_first = instance
        .get_typed_func::<(), i32>(&mut store, "read-first")
        .unwrap();
    let read_second = instance
        .get_typed_func::<(), i32>(&mut store, "read-second")
        .unwrap();

    assert!(abort.call(&mut store, ()).is_err());
    assert_eq!(read_first.call(&mut store, ()).unwrap(), 0);
    assert_eq!(read_second.call(&mut store, ()).unwrap(), 0);
    assert_eq!(current_thread_transaction_for_test(), None);

    success.call(&mut store, ()).unwrap();
    assert_eq!(read_first.call(&mut store, ()).unwrap(), 3);
    assert_eq!(read_second.call(&mut store, ()).unwrap(), 4);
    assert_eq!(current_thread_transaction_for_test(), None);
}

transaction_global_test! {
fn native_tglobal_initializers_observe_prior_transactional_globals(transaction_test_module) {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tglobal $first i32 (i32.const 17))
              (tglobal $second i32 (tglobal.get $first))
              (tfunc (export "read") (result i32)
                (tglobal.get $second)))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 17);
}
}

transaction_global_test! {
fn native_direct_linking_rejects_cross_namespace_entity_imports(transaction_test_module) {
    let engine = crate::Engine::default();
    let producer = transaction_test_module(
        &engine,
        r#"
            (module
              (table (export "table") 0 funcref)
              (ttable (export "ttable") 0 funcref)
              (memory (export "memory") 0)
              (tmemory (export "tmemory") 0)
              (global (export "global") i32 (i32.const 0))
              (tglobal (export "tglobal") i32 (i32.const 0)))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let producer = crate::Instance::new(&mut store, &producer, &[]).unwrap();
    let mut linker = crate::Linker::new(&engine);
    linker.instance(&mut store, "producer", producer).unwrap();

    for (desc, wat) in [
        (
            "transactional table as ordinary table",
            r#"(module (import "producer" "ttable" (table 0 funcref)))"#,
        ),
        (
            "ordinary table as transactional table",
            r#"(module (import "producer" "table" (ttable 0 funcref)))"#,
        ),
        (
            "transactional memory as ordinary memory",
            r#"(module (import "producer" "tmemory" (memory 0)))"#,
        ),
        (
            "ordinary memory as transactional memory",
            r#"(module (import "producer" "memory" (tmemory 0)))"#,
        ),
        (
            "transactional global as ordinary global",
            r#"(module (import "producer" "tglobal" (global i32)))"#,
        ),
        (
            "ordinary global as transactional global",
            r#"(module (import "producer" "global" (tglobal i32)))"#,
        ),
    ] {
        let consumer = transaction_test_module(&engine, wat);
        assert!(
            linker.instantiate(&mut store, &consumer).is_err(),
            "direct linker accepted {desc}"
        );
    }
}
}

#[test]
fn native_transactional_resources_count_toward_module_and_store_limits() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(&engine, "(module (tmemory 2) (ttable 3 funcref))");
    let required = module.resources_required();
    assert_eq!(required.num_memories, 1);
    assert_eq!(required.max_initial_memory_size, Some(2));
    assert_eq!(required.num_tables, 1);
    assert_eq!(required.max_initial_table_size, Some(3));

    let memory_only = transaction_test_module(&engine, "(module (tmemory 0))");
    let mut memory_store = crate::Store::new(
        &engine,
        crate::StoreLimitsBuilder::new().memories(0).build(),
    );
    memory_store.limiter(|limits| limits);
    assert!(crate::Instance::new(&mut memory_store, &memory_only, &[]).is_err());

    let table_only = transaction_test_module(&engine, "(module (ttable 0 funcref))");
    let mut table_store =
        crate::Store::new(&engine, crate::StoreLimitsBuilder::new().tables(0).build());
    table_store.limiter(|limits| limits);
    assert!(crate::Instance::new(&mut table_store, &table_only, &[]).is_err());
}

transaction_global_test! {
fn native_runtime_enumeration_includes_transactional_physical_slots(transaction_test_module) {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (memory 0)
              (tmemory 0)
              (table 0 funcref)
              (ttable 0 funcref)
              (global i32 (i32.const 0))
              (tglobal i32 (i32.const 0)))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();

    #[cfg(feature = "coredump")]
    {
        assert_eq!(instance.all_memories(store.as_store_opaque()).count(), 2);
        assert_eq!(instance.all_globals(store.as_store_opaque()).count(), 2);
    }

    let store = store.as_store_opaque();
    assert_eq!(store.all_memories().count(), 2);
    let mut table_count = 0;
    store.for_each_table(|_, _| table_count += 1);
    assert_eq!(table_count, 2);
    let mut global_count = 0;
    store.for_each_global(|_, _| global_count += 1);
    assert_eq!(global_count, 2);
}
}

#[test]
fn native_exported_tmemory_copy_api_tracks_active_data_and_commits() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory $m (export "m") 1 2)
              (tdata (tmemory $m) (i32.const 0) "INIT")
              (tfunc (export "write")
                (i32.tstore $m (i32.const 0) (i32.const 0x44434241))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    assert!(instance.get_memory(&mut store, "m").is_none());
    let memory = instance.get_transactional_memory(&mut store, "m").unwrap();
    let mut bytes = [0; 4];

    memory.read(&store, 0, &mut bytes).unwrap();
    assert_eq!(&bytes, b"INIT");

    instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap()
        .call(&mut store, ())
        .unwrap();
    memory.read(&store, 0, &mut bytes).unwrap();
    assert_eq!(&bytes, b"ABCD");

    // Host mutations join an already-active transaction rather than directly
    // changing the sidecar. The copy API continues to expose committed bytes,
    // and abort discards both the staged bytes and staged size.
    {
        let store = store.as_context_mut().0;
        let region = store.transaction_region_runtime().clone();
        store
            .transaction_state_mut()
            .begin_with_region_runtime(&region)
            .unwrap();
    }
    memory.write(&mut store, 0, b"DROP").unwrap();
    assert_eq!(memory.grow(&mut store, 1).unwrap(), 1);
    memory.read(&store, 0, &mut bytes).unwrap();
    assert_eq!(&bytes, b"ABCD");
    assert_eq!(memory.size(&store), 1);
    {
        let store = store.as_context_mut().0;
        let (state, objects) = store.transaction_state_and_object_table_mut();
        state.abort_allocated_objects(objects).unwrap();
    }
    memory.read(&store, 0, &mut bytes).unwrap();
    assert_eq!(&bytes, b"ABCD");
    assert_eq!(memory.size(&store), 1);

    memory.write(&mut store, 4, b"HOST").unwrap();
    memory.read(&store, 4, &mut bytes).unwrap();
    assert_eq!(&bytes, b"HOST");
    assert_eq!(memory.grow(&mut store, 1).unwrap(), 1);
    assert_eq!(memory.size(&store), 2);
}

transaction_global_test! {
fn native_transactional_exports_keep_public_type_identity(transaction_test_module) {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tglobal (export "g") i32 (i32.const 0))
              (ttable (export "t") 0 tfuncref)
              (tmemory (export "m") 1))
        "#,
    );

    for export in module.exports() {
        match export.name() {
            "g" => assert!(matches!(
                export.ty(),
                crate::ExternType::TransactionalGlobal(_)
            )),
            "t" => assert!(matches!(
                export.ty(),
                crate::ExternType::TransactionalTable(_)
            )),
            "m" => assert!(matches!(
                export.ty(),
                crate::ExternType::TransactionalMemory(_)
            )),
            name => panic!("unexpected export {name}"),
        }
    }

    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    assert!(instance.get_global(&mut store, "g").is_none());
    assert!(instance.get_table(&mut store, "t").is_none());
    assert!(instance.get_memory(&mut store, "m").is_none());
    assert!(instance.get_transactional_global(&mut store, "g").is_some());
    assert!(instance.get_transactional_table(&mut store, "t").is_some());
    assert!(instance.get_transactional_memory(&mut store, "m").is_some());

    for export in module.exports() {
        assert!(export.ty().default_value(&mut store).is_err());
    }

    let importer = transaction_test_module(
        &engine,
        r#"
            (module
              (import "provider" "g" (tglobal i32))
              (import "provider" "t" (ttable 0 tfuncref))
              (import "provider" "m" (tmemory 1)))
        "#,
    );
    let imports = [
        instance
            .get_transactional_global(&mut store, "g")
            .unwrap()
            .into(),
        instance
            .get_transactional_table(&mut store, "t")
            .unwrap()
            .into(),
        instance
            .get_transactional_memory(&mut store, "m")
            .unwrap()
            .into(),
    ];
    crate::Instance::new(&mut store, &importer, &imports).unwrap();
}
}

#[test]
#[cfg(feature = "coredump")]
fn native_tmemory_coredump_serializes_committed_sidecar_bytes() {
    let mut config = crate::Config::new();
    config.coredump_on_trap(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory $m (export "m") 1)
              (tdata (tmemory $m) (i32.const 0) "INIT")
              (tfunc (export "write")
                (i32.tstore $m (i32.const 0) (i32.const 0x44434241)))
            )
            "#,
    );
    let consumer = transaction_test_module(
        &engine,
        r#"
            (module
              (import "env" "a" (tmemory 1))
              (import "env" "b" (tmemory 1))
              (func (export "trap") unreachable))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap()
        .call(&mut store, ())
        .unwrap();
    let memory = instance.get_transactional_memory(&mut store, "m").unwrap();
    let consumer =
        crate::Instance::new(&mut store, &consumer, &[memory.into(), memory.into()]).unwrap();
    let error = consumer
        .get_typed_func::<(), ()>(&mut store, "trap")
        .unwrap()
        .call(&mut store, ())
        .unwrap_err();
    let dump = error.downcast_ref::<crate::WasmCoreDump>().unwrap();
    assert_eq!(dump.transactional_memories().len(), 1);
    let bytes = dump.serialize(&mut store, "transactional-memory");

    let mut saw_tmemory = false;
    let mut saw_committed_tdata = false;
    for payload in wasmparser::Parser::new(0).parse_all(&bytes) {
        match payload.unwrap() {
            wasmparser::Payload::MemorySection(section) => {
                saw_tmemory |= section.into_iter().any(|memory| {
                    memory.unwrap().namespace == wasmparser::EntityNamespace::Transactional
                });
            }
            wasmparser::Payload::DataSection(section) => {
                saw_committed_tdata |= section.into_iter().any(|data| {
                    let data = data.unwrap();
                    data.namespace == wasmparser::EntityNamespace::Transactional
                        && data.data == b"ABCD"
                });
            }
            _ => {}
        }
    }
    assert!(saw_tmemory);
    assert!(saw_committed_tdata);
}

#[test]
#[cfg(feature = "threads")]
fn native_shared_tmemory_preserves_namespace_during_linking() {
    let mut config = crate::Config::new();
    config.wasm_threads(true);
    config.shared_memory(true);
    let engine = crate::Engine::new(&config).unwrap();
    let transactional_provider =
        transaction_test_module(&engine, r#"(module (tmemory (export "m") 1 1 shared))"#);
    let ordinary_provider =
        transaction_test_module(&engine, r#"(module (memory (export "m") 1 1 shared))"#);
    let transactional_consumer = transaction_test_module(
        &engine,
        r#"(module (import "env" "m" (tmemory 1 1 shared)))"#,
    );
    let ordinary_consumer = transaction_test_module(
        &engine,
        r#"(module (import "env" "m" (memory 1 1 shared)))"#,
    );
    let mut store = crate::Store::new(&engine, ());
    let transactional = crate::Instance::new(&mut store, &transactional_provider, &[]).unwrap();
    let ordinary = crate::Instance::new(&mut store, &ordinary_provider, &[]).unwrap();
    let transactional_memory = transactional
        .get_transactional_memory(&mut store, "m")
        .unwrap();
    assert!(transactional.get_shared_memory(&mut store, "m").is_none());
    let ordinary_memory = ordinary.get_shared_memory(&mut store, "m").unwrap();

    crate::Instance::new(
        &mut store,
        &transactional_consumer,
        &[transactional_memory.clone().into()],
    )
    .unwrap();
    assert!(
        crate::Instance::new(
            &mut store,
            &ordinary_consumer,
            &[transactional_memory.into()]
        )
        .is_err()
    );
    assert!(
        crate::Instance::new(
            &mut store,
            &transactional_consumer,
            &[ordinary_memory.into()]
        )
        .is_err()
    );
}

#[test]
#[cfg(feature = "component-model")]
fn component_transactional_core_alias_returns_structured_error() {
    let mut module = wasm_encoder::Module::new();
    let mut memories = wasm_encoder::MemorySection::new();
    memories.memory(wasm_encoder::MemoryType {
        namespace: wasm_encoder::EntityNamespace::Transactional,
        minimum: 0,
        maximum: None,
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    module.section(&memories);
    let mut exports = wasm_encoder::ExportSection::new();
    exports.export("m", wasm_encoder::ExportKind::TMemory, 0);
    module.section(&exports);

    let mut component = wasm_encoder::Component::new();
    component.section(&wasm_encoder::ModuleSection(&module));
    let mut instances = wasm_encoder::InstanceSection::new();
    instances.instantiate(0, core::iter::empty::<(&str, wasm_encoder::ModuleArg)>());
    component.section(&instances);
    let mut aliases = wasm_encoder::ComponentAliasSection::new();
    aliases.alias(wasm_encoder::Alias::CoreInstanceExport {
        instance: 0,
        kind: wasm_encoder::ExportKind::TMemory,
        name: "m",
    });
    component.section(&aliases);

    let engine = crate::Engine::default();
    let error = match crate::component::Component::new(&engine, component.finish()) {
        Ok(_) => panic!("transactional core alias unexpectedly compiled"),
        Err(error) => error,
    };
    let error = format!("{error:?}");
    assert!(
        error.contains("transactional core aliases in components are not supported"),
        "{error}"
    );
}

#[test]
fn mock_transaction_read_after_write_uses_pending_store_scratch() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "write_read") (result i32)
                (i32.tstore (i32.const 0) (i32.const 77))
                (i32.tload (i32.const 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write_read = instance
        .get_typed_func::<(), i32>(&mut store, "write_read")
        .unwrap();

    assert_eq!(write_read.call(&mut store, ()).unwrap(), 77);
}

#[test]
fn mock_transaction_tmemory_trap_clears_active_transaction() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "trap")
                (i32.tstore (i32.const 0) (i32.const 42))
                (drop (i32.tload (i32.const 65536))))
              (tfunc (export "write")
                (i32.tstore (i32.const 0) (i32.const 7)))
              (tfunc (export "read") (result i32)
                (i32.tload (i32.const 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let trap = instance
        .get_typed_func::<(), ()>(&mut store, "trap")
        .unwrap();
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    assert!(trap.call(&mut store, ()).is_err());
    assert_eq!(read.call(&mut store, ()).unwrap(), 0);

    write.call(&mut store, ()).unwrap();
    assert_eq!(read.call(&mut store, ()).unwrap(), 7);
}

#[test]
fn mock_transaction_plain_wasm_trap_clears_active_transaction() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "trap_after_tload")
                (drop (i32.tload (i32.const 0)))
                (unreachable))
              (tfunc (export "recover") (result i32)
                (i32.tload (i32.const 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let trap_after_tload = instance
        .get_typed_func::<(), ()>(&mut store, "trap_after_tload")
        .unwrap();
    let recover = instance
        .get_typed_func::<(), i32>(&mut store, "recover")
        .unwrap();

    trap_after_tload.call(&mut store, ()).unwrap_err();

    assert_eq!(recover.call(&mut store, ()).unwrap(), 0);
}

#[test]
fn mock_transaction_unexecuted_ttry_does_not_commit_caller_transaction() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc $maybe_begin (param i32)
                (local.get 0)
                (if
                  (then)))
              (func (export "write_then_fail")
                (tblock
                  ((i32.tstore (i32.const 0) (i32.const 42))
                   (tcall $maybe_begin (i32.const 0))
                   (tfail (i32.const 0)))
                  (else (drop))))
              (tfunc (export "read") (result i32)
                (i32.tload (i32.const 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write_then_fail = instance
        .get_typed_func::<(), ()>(&mut store, "write_then_fail")
        .unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    write_then_fail.call(&mut store, ()).unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 0);
}

#[test]
fn mock_transaction_store_uses_defined_memory_index_after_import() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "env" "ordinary" (memory 1))
              (tmemory $tx 1)
              (tfunc (export "write")
                (i32.tstore $tx (i32.const 0) (i32.const 55)))
              (tfunc (export "read_tx") (result i32)
                (i32.tload $tx (i32.const 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let ordinary = crate::Memory::new(&mut store, crate::MemoryType::new(1, None)).unwrap();
    let instance = crate::Instance::new(&mut store, &module, &[ordinary.into()]).unwrap();
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let read_tx = instance
        .get_typed_func::<(), i32>(&mut store, "read_tx")
        .unwrap();

    write.call(&mut store, ()).unwrap();

    assert_eq!(read_tx.call(&mut store, ()).unwrap(), 55);
}

#[test]
fn mock_transaction_store_uses_imported_tmemory_vmctx() {
    let engine = crate::Engine::default();
    let provider = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory $tx 1)
              (export "tx" (tmemory $tx)))
            "#,
    );
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "env" "tx" (tmemory $tx 1))
              (tfunc (export "write")
                (i32.tstore $tx (i32.const 0) (i32.const 66)))
              (tfunc (export "read_tx") (result i32)
                (i32.tload $tx (i32.const 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let provider = crate::Instance::new(&mut store, &provider, &[]).unwrap();
    let tx = provider.get_transactional_memory(&mut store, "tx").unwrap();
    let instance = crate::Instance::new(&mut store, &module, &[tx.into()]).unwrap();
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let read_tx = instance
        .get_typed_func::<(), i32>(&mut store, "read_tx")
        .unwrap();

    write.call(&mut store, ()).unwrap();

    assert_eq!(read_tx.call(&mut store, ()).unwrap(), 66);
}

#[test]
fn mock_transaction_tmemory_copy_preserves_distinct_import_vmctxs() {
    let engine = crate::Engine::default();
    let provider = |initial: i32| {
        transaction_test_module(
            &engine,
            &format!(
                r#"
                    (module
                      (tmemory $m (export "m") 1)
                      (tfunc (export "initialize")
                        (i32.tstore $m (i32.const 0) (i32.const {initial})))
                      (tfunc (export "read") (result i32)
                        (i32.tload $m (i32.const 0))))
                "#
            ),
        )
    };
    let source_module = provider(17);
    let destination_module = provider(34);
    let consumer = transaction_test_module(
        &engine,
        r#"
            (module
              (import "env" "dst" (tmemory $dst 1))
              (import "env" "src" (tmemory $src 1))
              (tfunc (export "copy")
                (tmemory.copy $dst $src (i32.const 0) (i32.const 0) (i32.const 4))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let source = crate::Instance::new(&mut store, &source_module, &[]).unwrap();
    let destination = crate::Instance::new(&mut store, &destination_module, &[]).unwrap();
    source
        .get_typed_func::<(), ()>(&mut store, "initialize")
        .unwrap()
        .call(&mut store, ())
        .unwrap();
    destination
        .get_typed_func::<(), ()>(&mut store, "initialize")
        .unwrap()
        .call(&mut store, ())
        .unwrap();
    let source_memory = source.get_transactional_memory(&mut store, "m").unwrap();
    let destination_memory = destination
        .get_transactional_memory(&mut store, "m")
        .unwrap();
    let consumer = crate::Instance::new(
        &mut store,
        &consumer,
        &[destination_memory.into(), source_memory.into()],
    )
    .unwrap();

    consumer
        .get_typed_func::<(), ()>(&mut store, "copy")
        .unwrap()
        .call(&mut store, ())
        .unwrap();

    assert_eq!(
        destination
            .get_typed_func::<(), i32>(&mut store, "read")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        17
    );
}

#[test]
fn mock_transaction_distinguishes_imported_and_local_tmemory_overlays() {
    let engine = crate::Engine::default();
    let provider = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory $tx 1)
              (export "tx" (tmemory $tx)))
            "#,
    );
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "env" "tx" (tmemory $imported 1))
              (tmemory $local 1)
              (tfunc (export "write_both")
                (i32.tstore $imported (i32.const 0) (i32.const 11))
                (i32.tstore $local (i32.const 0) (i32.const 22)))
              (tfunc (export "read_imported") (result i32)
                (i32.tload $imported (i32.const 0)))
              (tfunc (export "read_local") (result i32)
                (i32.tload $local (i32.const 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let provider = crate::Instance::new(&mut store, &provider, &[]).unwrap();
    let tx = provider.get_transactional_memory(&mut store, "tx").unwrap();
    let instance = crate::Instance::new(&mut store, &module, &[tx.into()]).unwrap();
    let write_both = instance
        .get_typed_func::<(), ()>(&mut store, "write_both")
        .unwrap();
    let read_imported = instance
        .get_typed_func::<(), i32>(&mut store, "read_imported")
        .unwrap();
    let read_local = instance
        .get_typed_func::<(), i32>(&mut store, "read_local")
        .unwrap();

    write_both.call(&mut store, ()).unwrap();

    assert_eq!(read_imported.call(&mut store, ()).unwrap(), 11);
    assert_eq!(read_local.call(&mut store, ()).unwrap(), 22);
}

#[test]
fn default_transaction_config_uses_minimal_vmemory_runtime() {
    let config = TransactionConfig::default();

    assert_eq!(config.tmemory_backend(), TMemoryBackend::VMemory);
    assert_eq!(
        config.tmemory_persistence_mode(),
        TMemoryPersistenceMode::ResearchPretendDaxPmem
    );
    assert_eq!(config.tmemory_file_backing(), None);
    assert_eq!(config.tmemory_dax_pmem_backing(), None);
    assert_eq!(
        config.concurrency_control(),
        TransactionConcurrencyPolicy::default_for_build()
    );
    assert_eq!(
        config.durability_policy(),
        DurabilityPolicy::VolatileRollbackOnly
    );
    assert_eq!(
        config.conflict_policy(),
        ConflictPolicy::AbortOrWizardDefault
    );
    assert_eq!(
        config.object_index_persistence_policy(),
        ObjectIndexPersistencePolicy::RebuildOnRecovery
    );
}

#[test]
fn transaction_config_rejects_uncompiled_concurrency_control() {
    let selected = TransactionConcurrencyPolicy::default_for_build();
    let uncompiled = match selected {
        TransactionConcurrencyPolicy::LockBased => TransactionConcurrencyPolicy::NoWaitAbort,
        _ => TransactionConcurrencyPolicy::LockBased,
    };

    let error = TransactionConfig::with_concurrency_control(uncompiled).unwrap_err();

    assert!(
        error
            .to_string()
            .contains("is not compiled into this build"),
        "{error:?}"
    );
}

#[test]
fn transaction_config_rejects_generic_file_backed_backend_selection() {
    assert!(
        TransactionConfig::with_tmemory_backend(TMemoryBackend::VMemory)
            .unwrap()
            .is_vmemory_only()
    );

    let error =
        TransactionConfig::with_tmemory_backend(TMemoryBackend::FileBackedMemory).unwrap_err();
    assert!(error.to_string().contains("requires explicit file backing"));
}

#[test]
fn transaction_config_accepts_file_backed_temp_mode() {
    let config = TransactionConfig::with_file_backed_tmemory_temp().unwrap();

    assert_eq!(config.tmemory_backend(), TMemoryBackend::FileBackedMemory);
    assert_eq!(
        config.tmemory_file_backing(),
        Some(TMemoryFileBacking::Temp)
    );
    assert!(!config.is_vmemory_only());
}

#[test]
fn transaction_config_accepts_file_backed_path_mode() {
    let path = std::path::PathBuf::from("/tmp/wasmtime-transaction-file-backed-test.tmemory");
    let config = TransactionConfig::with_file_backed_tmemory_path(path.clone()).unwrap();

    assert_eq!(config.tmemory_backend(), TMemoryBackend::FileBackedMemory);
    assert_eq!(
        config.tmemory_file_backing(),
        Some(TMemoryFileBacking::Path(path))
    );
    assert!(!config.is_vmemory_only());
    assert!(!config.has_existing_tmemory_backing());
}

#[test]
fn transaction_config_recognizes_existing_file_backed_path() {
    let path = std::path::PathBuf::from("/tmp/wasmtime-transaction-existing.tmemory");
    let config = TransactionConfig::with_file_backed_tmemory_existing_path(path).unwrap();

    assert!(config.has_existing_tmemory_backing());
}

#[test]
fn generic_file_backed_backend_selection_still_requires_file_mode() {
    let error =
        TransactionConfig::with_tmemory_backend(TMemoryBackend::FileBackedMemory).unwrap_err();
    assert!(error.to_string().contains("requires explicit file backing"));
}

#[test]
fn transaction_config_accepts_dax_pmem_backend() {
    let config = TransactionConfig::with_tmemory_backend(TMemoryBackend::DaxPmem).unwrap();

    assert_eq!(config.tmemory_backend(), TMemoryBackend::DaxPmem);
    assert_eq!(
        config.tmemory_dax_pmem_backing(),
        Some(TMemoryDaxPmemBacking::ResearchTemp)
    );
    assert_eq!(
        config.tmemory_persistence_mode(),
        TMemoryPersistenceMode::ResearchPretendDaxPmem
    );
    assert!(!config.is_vmemory_only());
    assert!(!config.has_path_backed_dax_pmem_tmemory());
    assert!(!config.has_existing_dax_pmem_tmemory());
}

#[test]
fn transaction_config_accepts_dax_pmem_fsdax_path() {
    let path = std::path::PathBuf::from("/pmem0/wasmtime-dcpmm/test.tmemory");
    let config = TransactionConfig::with_dax_pmem_fsdax_path(path.clone()).unwrap();

    assert_eq!(config.tmemory_backend(), TMemoryBackend::DaxPmem);
    assert_eq!(
        config.tmemory_dax_pmem_backing(),
        Some(TMemoryDaxPmemBacking::FsDaxPath(path))
    );
    assert_eq!(
        config.tmemory_persistence_mode(),
        TMemoryPersistenceMode::RequireDaxPmem
    );
    assert!(!config.is_vmemory_only());
    assert!(config.has_path_backed_dax_pmem_tmemory());
    assert!(!config.has_existing_dax_pmem_tmemory());
}

#[test]
fn transaction_config_marks_existing_dax_pmem_fsdax_path_as_path_backed() {
    let path = std::path::PathBuf::from("/pmem0/wasmtime-dcpmm/existing.tmemory");
    let config = TransactionConfig::with_dax_pmem_existing_fsdax_path(path).unwrap();

    assert!(config.has_path_backed_dax_pmem_tmemory());
    assert!(config.has_existing_dax_pmem_tmemory());
    assert!(config.has_existing_tmemory_backing());
}

#[test]
fn dax_pmem_multi_region_config_requires_dax_backend() {
    let regions = vec![
        TMemoryRegionConfig::new_for_test("/pmem0/wasmtime-a", 0x4000_0000_0000, 1 << 30),
        TMemoryRegionConfig::new_for_test("/pmem1/wasmtime-b", 0x5000_0000_0000, 1 << 30),
    ];
    let config = TransactionConfig::with_dax_pmem_fsdax_regions(regions.clone()).unwrap();
    assert_eq!(config.tmemory_backend(), TMemoryBackend::DaxPmem);
    assert_eq!(
        config.tmemory_dax_pmem_backing(),
        Some(TMemoryDaxPmemBacking::FsDaxRegions(regions))
    );
    assert_eq!(
        config.tmemory_persistence_mode(),
        TMemoryPersistenceMode::RequireDaxPmem
    );
    assert!(config.has_path_backed_dax_pmem_tmemory());
    assert!(!config.has_existing_dax_pmem_tmemory());
}

#[test]
fn file_backed_multi_region_config_requires_file_backend() {
    let regions = vec![
        TMemoryRegionConfig::new_for_test("/tmp/wasmtime-a", 0x6000_0000_0000, 1 << 30),
        TMemoryRegionConfig::new_for_test("/tmp/wasmtime-b", 0x7000_0000_0000, 1 << 30),
    ];
    let config = TransactionConfig::with_file_backed_tmemory_regions(regions.clone()).unwrap();
    assert_eq!(config.tmemory_backend(), TMemoryBackend::FileBackedMemory);
    assert_eq!(
        config.tmemory_file_backing(),
        Some(TMemoryFileBacking::Regions(regions))
    );
}

#[test]
fn existing_file_backed_multi_region_config_uses_existing_regions() {
    let regions = vec![
        TMemoryRegionConfig::new_for_test("/tmp/wasmtime-existing-a", 0x6000_0000_0000, 1 << 30),
        TMemoryRegionConfig::new_for_test("/tmp/wasmtime-existing-b", 0x7000_0000_0000, 1 << 30),
    ];
    let config =
        TransactionConfig::with_file_backed_tmemory_existing_regions(regions.clone()).unwrap();
    assert_eq!(config.tmemory_backend(), TMemoryBackend::FileBackedMemory);
    assert_eq!(
        config.tmemory_file_backing(),
        Some(TMemoryFileBacking::ExistingRegions(regions))
    );
    assert!(config.has_existing_tmemory_backing());
}

#[test]
fn existing_dax_pmem_multi_region_config_is_existing_path_backed() {
    let regions = vec![
        TMemoryRegionConfig::new_for_test("/pmem0/wasmtime-existing-a", 0x4000_0000_0000, 1 << 30),
        TMemoryRegionConfig::new_for_test("/pmem1/wasmtime-existing-b", 0x5000_0000_0000, 1 << 30),
    ];
    let config = TransactionConfig::with_dax_pmem_existing_fsdax_regions(regions.clone()).unwrap();
    assert_eq!(
        config.tmemory_dax_pmem_backing(),
        Some(TMemoryDaxPmemBacking::ExistingFsDaxRegions(regions))
    );
    assert!(config.has_path_backed_dax_pmem_tmemory());
    assert!(config.has_existing_dax_pmem_tmemory());
}

#[test]
fn multi_region_config_rejects_empty_region_list() {
    let error = TransactionConfig::with_file_backed_tmemory_regions(vec![])
        .unwrap_err()
        .to_string();
    assert!(error.contains("at least one region"));
}

#[test]
fn multi_region_config_rejects_empty_dax_region_path() {
    let error =
        TransactionConfig::with_dax_pmem_fsdax_regions(vec![TMemoryRegionConfig::new_for_test(
            "",
            0x4000_0000_0000,
            1 << 30,
        )])
        .unwrap_err()
        .to_string();
    assert!(error.contains("DAX PMEM fsdax path cannot be empty"));
}

#[test]
fn multi_region_config_rejects_empty_file_region_path() {
    let error = TransactionConfig::with_file_backed_tmemory_regions(vec![
        TMemoryRegionConfig::new_for_test("", 0x6000_0000_0000, 1 << 30),
    ])
    .unwrap_err()
    .to_string();
    assert!(error.contains("file-backed tmemory path cannot be empty"));
}

#[test]
fn multi_region_config_rejects_zero_reserved_length() {
    let error = TransactionConfig::with_file_backed_tmemory_regions(vec![
        TMemoryRegionConfig::new_for_test("/tmp/wasmtime-zero", 0x6000_0000_0000, 0),
    ])
    .unwrap_err()
    .to_string();
    assert!(error.contains("reserved length"));
}

#[test]
fn multi_region_config_rejects_region_window_overflow() {
    let error = TransactionConfig::with_file_backed_tmemory_regions(vec![
        TMemoryRegionConfig::new_for_test("/tmp/wasmtime-overflow", usize::MAX, 1),
    ])
    .unwrap_err()
    .to_string();
    assert!(error.contains("overflow"));
}

#[test]
fn multi_region_config_rejects_overlapping_windows() {
    let error = TransactionConfig::with_file_backed_tmemory_regions(vec![
        TMemoryRegionConfig::new_for_test("/tmp/wasmtime-overlap-a", 0x6000_0000_0000, 1 << 30),
        TMemoryRegionConfig::new_for_test("/tmp/wasmtime-overlap-b", 0x6000_1000_0000, 1 << 30),
    ])
    .unwrap_err()
    .to_string();
    assert!(error.contains("overlap"));
}

#[test]
fn multi_region_config_rejects_duplicate_region_paths() {
    let error = TransactionConfig::with_file_backed_tmemory_regions(vec![
        TMemoryRegionConfig::new_for_test("/tmp/wasmtime-duplicate", 0x6000_0000_0000, 1 << 30),
        TMemoryRegionConfig::new_for_test("/tmp/wasmtime-duplicate", 0x7000_0000_0000, 1 << 30),
    ])
    .unwrap_err()
    .to_string();
    assert!(error.contains("duplicate region path"));
}

#[test]
fn multi_region_config_rejects_lexically_equivalent_region_paths() {
    let cwd = std::env::current_dir().unwrap();
    let path = "target/wasmtime-lexically-equivalent-region";

    let error = TransactionConfig::with_file_backed_tmemory_regions(vec![
        TMemoryRegionConfig::new_for_test(cwd.join(path), 0x6000_0000_0000, 1 << 30),
        TMemoryRegionConfig::new_for_test(
            "target/./wasmtime-lexically-equivalent-region",
            0x7000_0000_0000,
            1 << 30,
        ),
    ])
    .unwrap_err()
    .to_string();
    assert!(error.contains("duplicate region path"));
}

#[cfg(unix)]
#[test]
fn dax_pmem_multi_region_backing_uses_backend_validation_instead_of_not_implemented() {
    let dir = tempfile::tempdir().unwrap();
    let reserved_len = 8 * crate::runtime::vm::block_region::BLOCK_SIZE;
    let regions = vec![
        TMemoryRegionConfig::new_for_test(
            dir.path().join("dax-a.tmemory"),
            0x4000_0000_0000,
            reserved_len,
        ),
        TMemoryRegionConfig::new_for_test(
            dir.path().join("dax-b.tmemory"),
            0x4000_0100_0000,
            reserved_len,
        ),
    ];
    let config = TransactionConfig::with_dax_pmem_fsdax_regions(regions).unwrap();

    let error = crate::runtime::vm::TMemory::new(config, 1, Some(9))
        .unwrap_err()
        .to_string();

    assert!(
        !error.contains("multi-region DAX PMEM tmemory is not implemented yet"),
        "{error}"
    );
    assert!(
        !error.contains("DAX PMEM persistence mode does not match backing"),
        "{error}"
    );
    assert!(
        error.contains("does not have the DAX inode attribute")
            || error.contains("failed to statx DAX PMEM fsdax path")
            || error.contains("unsupported on this target"),
        "{error}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn file_backed_multi_region_backing_constructs_commits_and_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let region_a = TMemoryRegionConfig::new_for_test(
        dir.path().join("region-a.tmemory"),
        0x5000_0000_0000,
        crate::runtime::vm::block_region::BLOCK_SIZE,
    );
    let region_b = TMemoryRegionConfig::new_for_test(
        dir.path().join("region-b.tmemory"),
        0x5000_0010_0000,
        crate::runtime::vm::block_region::BLOCK_SIZE,
    );
    let regions = vec![region_a.clone(), region_b.clone()];
    let boundary = crate::runtime::vm::block_region::BLOCK_SIZE;
    let requested_capacity = 9 * 64 * 1024;

    {
        let config = TransactionConfig::with_file_backed_tmemory_regions(regions.clone()).unwrap();
        let mut tmemory = crate::runtime::vm::TMemory::new(config, 9, Some(9)).unwrap();

        assert_eq!(tmemory.byte_capacity(), requested_capacity);
        tmemory.commit_range(8, &[1, 2, 3, 4]).unwrap();
        tmemory.commit_range(boundary + 8, &[5, 6, 7, 8]).unwrap();

        assert_eq!(tmemory.read_committed(8..12).unwrap(), vec![1, 2, 3, 4]);
        assert_eq!(
            tmemory.read_committed(boundary + 8..boundary + 12).unwrap(),
            vec![5, 6, 7, 8]
        );
    }

    let config = TransactionConfig::with_file_backed_tmemory_existing_regions(regions).unwrap();
    let reopened = crate::runtime::vm::TMemory::new(config, 9, Some(9)).unwrap();

    assert_eq!(reopened.byte_capacity(), 2 * boundary);
    assert_eq!(reopened.read_committed(8..12).unwrap(), vec![1, 2, 3, 4]);
    assert_eq!(
        reopened
            .read_committed(boundary + 8..boundary + 12)
            .unwrap(),
        vec![5, 6, 7, 8]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn file_backed_multi_region_backing_without_max_pages_grows_into_second_region() {
    let dir = tempfile::tempdir().unwrap();
    let region_a = TMemoryRegionConfig::new_for_test(
        dir.path().join("region-a.tmemory"),
        0x5100_0000_0000,
        crate::runtime::vm::block_region::BLOCK_SIZE,
    );
    let region_b = TMemoryRegionConfig::new_for_test(
        dir.path().join("region-b.tmemory"),
        0x5100_0010_0000,
        crate::runtime::vm::block_region::BLOCK_SIZE,
    );
    let region_c = TMemoryRegionConfig::new_for_test(
        dir.path().join("region-c.tmemory"),
        0x5100_0020_0000,
        crate::runtime::vm::block_region::BLOCK_SIZE,
    );
    let boundary = crate::runtime::vm::block_region::BLOCK_SIZE;
    let config =
        TransactionConfig::with_file_backed_tmemory_regions(vec![region_a, region_b, region_c])
            .unwrap();
    let mut tmemory = crate::runtime::vm::TMemory::new(config, 1, None).unwrap();

    assert_eq!(tmemory.byte_capacity(), 64 * 1024);
    assert!(tmemory.can_grow_to_pages(9));

    tmemory.commit_range(8, &[1, 2, 3, 4]).unwrap();
    tmemory.grow_to_pages(9).unwrap();
    tmemory.commit_range(boundary + 8, &[5, 6, 7, 8]).unwrap();

    assert_eq!(tmemory.byte_len(), 9 * 64 * 1024);
    assert_eq!(tmemory.byte_capacity(), 9 * 64 * 1024);
    assert_eq!(tmemory.read_committed(8..12).unwrap(), vec![1, 2, 3, 4]);
    assert_eq!(
        tmemory.read_committed(boundary + 8..boundary + 12).unwrap(),
        vec![5, 6, 7, 8]
    );
}

#[test]
fn transaction_config_rejects_empty_dax_pmem_fsdax_path() {
    let error = TransactionConfig::with_dax_pmem_fsdax_path(std::path::PathBuf::new())
        .unwrap_err()
        .to_string();

    assert!(
        error.contains("DAX PMEM fsdax path cannot be empty"),
        "{error}"
    );
}

#[test]
fn transaction_config_defaults_to_rebuild_on_recovery_object_index_policy() {
    let config = TransactionConfig::default();
    assert_eq!(
        config.object_index_persistence_policy(),
        ObjectIndexPersistencePolicy::RebuildOnRecovery
    );
}

#[test]
fn transaction_config_rejects_persistent_index_policy_for_now() {
    let error = TransactionConfig::with_object_index_persistence_policy(
        ObjectIndexPersistencePolicy::PersistentIndex,
    )
    .unwrap_err();
    assert!(error.to_string().contains("PersistentIndex"));
}

#[test]
fn begin_commit_and_abort_clear_active_transaction() {
    clear_current_thread_transaction_for_test();
    let mut state = TransactionState::default();

    let first = state.begin().unwrap();
    assert_eq!(state.active_transaction(), Some(first));
    assert_eq!(current_thread_transaction_for_test(), Some(first));
    state.commit().unwrap();
    assert_eq!(state.active_transaction(), None);
    assert_eq!(current_thread_transaction_for_test(), None);

    let second = state.begin().unwrap();
    assert_eq!(state.active_transaction(), Some(second));
    assert_eq!(current_thread_transaction_for_test(), Some(second));
    state.abort().unwrap();
    assert_eq!(state.active_transaction(), None);
    assert_eq!(current_thread_transaction_for_test(), None);
}

#[test]
fn transaction_constructor_boundary_result_composition_preserves_both_errors() {
    let operation = Err::<u32, _>(crate::format_err!("injected constructor operation failure"));
    let cleanup = Err(crate::format_err!("injected constructor cleanup failure"));

    let error = combine_operation_and_cleanup_results(
        operation,
        cleanup,
        "failed to finish transaction constructor boundary",
    )
    .unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("injected constructor operation failure"),
        "{message}"
    );
    assert!(
        message.contains("injected constructor cleanup failure"),
        "{message}"
    );
}

#[test]
fn commit_success_policy_hook_preserves_default_commit_behavior() {
    let mut state = TransactionState::default();
    let transaction = state.begin().unwrap();

    state.stage_global(0, GlobalSnapshot::I32(7)).unwrap();
    state.complete_commit().unwrap();

    assert_eq!(state.active_transaction(), None);
    assert_ne!(transaction.as_raw(), 0);
}

#[test]
fn commit_applies_only_latest_staged_records() {
    let mut state = TransactionState::default();
    state.begin().unwrap();
    state.stage_memory_size(0, 1).unwrap();
    state.stage_memory_size(0, 2).unwrap();
    state.stage_global(3, GlobalSnapshot::I64(11)).unwrap();
    state.stage_global(3, GlobalSnapshot::I64(22)).unwrap();
    state
        .stage_memory_granule(0, 7, vec![0x11; TMEMORY_GRANULE_SIZE])
        .unwrap();
    state
        .stage_memory_granule(0, 7, vec![0x22; TMEMORY_GRANULE_SIZE])
        .unwrap();

    let mut applied = Vec::new();
    state
        .commit_with(|record| {
            applied.push(record.clone());
            Ok(())
        })
        .unwrap();

    assert_eq!(
        applied,
        [
            StagedRecord::Global {
                owner_instance: None,
                global_index: 3,
                value: GlobalSnapshot::I64(22)
            },
            StagedRecord::MemoryGranule {
                owner_instance: None,
                memory_index: 0,
                granule_index: 7,
                bytes: vec![0x22; TMEMORY_GRANULE_SIZE]
            },
            StagedRecord::MemorySize {
                owner_instance: None,
                memory_index: 0,
                new_pages: 2
            },
        ]
    );
}

#[test]
fn abort_drops_staged_records_without_apply() {
    let mut state = TransactionState::default();
    state.begin().unwrap();
    state.stage_memory_size(0, 9).unwrap();
    state.stage_global(3, GlobalSnapshot::I32(4)).unwrap();
    state
        .stage_memory_granule(0, 7, vec![0x11; TMEMORY_GRANULE_SIZE])
        .unwrap();

    state.abort().unwrap();
    assert_eq!(state.active_transaction(), None);

    state.begin().unwrap();
    let mut applied = Vec::new();
    state
        .commit_with(|record| {
            applied.push(record.clone());
            Ok(())
        })
        .unwrap();

    assert!(applied.is_empty());
}

#[test]
fn duplicate_granule_write_updates_one_staged_buffer() {
    let mut state = TransactionState::default();
    state.begin().unwrap();

    assert!(
        state
            .stage_memory_granule(0, 7, vec![0x11; TMEMORY_GRANULE_SIZE])
            .unwrap()
    );
    assert!(
        !state
            .stage_memory_granule(0, 7, vec![0x22; TMEMORY_GRANULE_SIZE])
            .unwrap()
    );

    let staged = state.staged_memory_granule(0, 7).unwrap();
    assert_eq!(staged, &[0x22; TMEMORY_GRANULE_SIZE]);
}

#[test]
fn memory_granule_acquisition_requires_active_transaction() {
    let mut state = TransactionState::default();

    assert!(state.acquire_memory_granule_read(0, 7).is_err());
    assert!(
        state
            .acquire_memory_granule_write(0, 7, vec![0x11; TMEMORY_GRANULE_SIZE])
            .is_err()
    );
}

#[test]
fn read_and_write_granule_acquisition_tracks_owned_sets() {
    let mut state = TransactionState::default();
    state.begin().unwrap();

    assert!(state.acquire_memory_granule_read(0, 7).unwrap());
    assert!(!state.acquire_memory_granule_read(0, 7).unwrap());
    assert!(state.owns_memory_granule_read(0, 7));
    assert!(!state.owns_memory_granule_write(0, 7));

    assert!(
        state
            .acquire_memory_granule_write(0, 7, vec![0x11; TMEMORY_GRANULE_SIZE])
            .unwrap()
    );
    assert!(
        !state
            .acquire_memory_granule_write(0, 7, vec![0x22; TMEMORY_GRANULE_SIZE])
            .unwrap()
    );
    assert!(state.owns_memory_granule_read(0, 7));
    assert!(state.owns_memory_granule_write(0, 7));

    assert_eq!(
        state.staged_memory_granule(0, 7).unwrap(),
        &[0x22; TMEMORY_GRANULE_SIZE]
    );
}

#[test]
fn stage_memory_write_splits_cross_granule_write() {
    let mut backing = vec![0x11; TMEMORY_GRANULE_SIZE * 2];
    backing[TMEMORY_GRANULE_SIZE..].fill(0x22);
    let mut state = TransactionState::default();
    state.begin().unwrap();

    let addr = u64::try_from(TMEMORY_GRANULE_SIZE - 2).unwrap();
    state
        .stage_memory_write(0, addr, &[0xaa, 0xbb, 0xcc, 0xdd], &backing)
        .unwrap();

    let first = state.staged_memory_granule(0, 0).unwrap();
    let second = state.staged_memory_granule(0, 1).unwrap();
    assert_eq!(
        &first[..TMEMORY_GRANULE_SIZE - 2],
        &backing[..TMEMORY_GRANULE_SIZE - 2]
    );
    assert_eq!(&first[TMEMORY_GRANULE_SIZE - 2..], &[0xaa, 0xbb]);
    assert_eq!(&second[..2], &[0xcc, 0xdd]);
    assert_eq!(&second[2..], &backing[TMEMORY_GRANULE_SIZE + 2..]);
    assert!(state.owns_memory_granule_read(0, 0));
    assert!(state.owns_memory_granule_write(0, 0));
    assert!(state.owns_memory_granule_read(0, 1));
    assert!(state.owns_memory_granule_write(0, 1));
}

#[test]
fn read_memory_overlay_preserves_unwritten_staged_bytes() {
    let backing = vec![0x10; TMEMORY_GRANULE_SIZE];
    let mut state = TransactionState::default();
    state.begin().unwrap();

    state
        .stage_memory_write(0, 10, &[0xaa, 0xbb], &backing)
        .unwrap();
    state.stage_memory_write(0, 12, &[0xcc], &backing).unwrap();

    let read = state.read_memory_overlay(0, 8, 6, &backing).unwrap();
    let mut expected_read = backing[8..14].to_vec();
    expected_read[2..5].copy_from_slice(&[0xaa, 0xbb, 0xcc]);
    assert_eq!(read, expected_read);

    let mut expected_granule = backing.clone();
    expected_granule[10..13].copy_from_slice(&[0xaa, 0xbb, 0xcc]);
    assert_eq!(
        state.staged_memory_granule(0, 0).unwrap(),
        expected_granule.as_slice()
    );
}

#[test]
fn memory_overlay_helpers_reject_out_of_bounds_access() {
    let backing = vec![0; 8];
    let mut state = TransactionState::default();
    state.begin().unwrap();

    let write_error = state
        .stage_memory_write(0, 7, &[0xaa, 0xbb], &backing)
        .unwrap_err();
    assert!(
        write_error
            .to_string()
            .contains("out of bounds tmemory access")
    );

    let read_error = state.read_memory_overlay(0, 7, 2, &backing).unwrap_err();
    assert!(
        read_error
            .to_string()
            .contains("out of bounds tmemory access")
    );
}

#[test]
fn read_memory_overlay_tracks_read_ownership_for_touched_granules() {
    let backing = vec![0; TMEMORY_GRANULE_SIZE * 2];
    let mut state = TransactionState::default();
    state.begin().unwrap();

    let addr = u64::try_from(TMEMORY_GRANULE_SIZE - 1).unwrap();
    assert_eq!(
        state.read_memory_overlay(0, addr, 2, &backing).unwrap(),
        vec![0, 0]
    );

    assert!(state.owns_memory_granule_read(0, 0));
    assert!(state.owns_memory_granule_read(0, 1));
    assert!(!state.owns_memory_granule_write(0, 0));
    assert!(!state.owns_memory_granule_write(0, 1));
}

#[test]
fn pending_memory_store_scratch_acquires_write_ownership_for_touched_granules() {
    let mut state = TransactionState::default();
    state.begin().unwrap();
    let owner = InstanceId::from_u32(1);

    let addr = u64::try_from(TMEMORY_GRANULE_SIZE - 1).unwrap();
    state
        .set_memory_store_scratch(owner, 0, addr, vec![0xaa, 0xbb])
        .unwrap();

    assert!(state.owns_memory_granule_write_owned(Some(owner), 0, 0));
    assert!(state.owns_memory_granule_write_owned(Some(owner), 0, 1));
}

#[test]
fn commit_releases_lock_based_ownership_for_next_transaction() {
    let mut state = TransactionState::default();
    state.begin().unwrap();
    state
        .acquire_memory_granule_write(0, 0, vec![0xaa; TMEMORY_GRANULE_SIZE])
        .unwrap();

    state.commit().unwrap();

    state.begin().unwrap();
    state.acquire_memory_granule_read(0, 0).unwrap();
}

#[test]
fn abort_releases_lock_based_ownership_for_next_transaction() {
    let mut state = TransactionState::default();
    state.begin().unwrap();
    state
        .acquire_memory_granule_write(0, 0, vec![0xaa; TMEMORY_GRANULE_SIZE])
        .unwrap();

    state.abort().unwrap();

    state.begin().unwrap();
    state.acquire_memory_granule_read(0, 0).unwrap();
}

#[test]
fn fail_releases_lock_based_ownership_for_next_transaction() {
    let mut state = TransactionState::default();
    state.begin().unwrap();
    state
        .acquire_memory_granule_write(0, 0, vec![0xaa; TMEMORY_GRANULE_SIZE])
        .unwrap();

    state.fail().unwrap();

    state.begin().unwrap();
    state.acquire_memory_granule_read(0, 0).unwrap();
}

#[test]
fn generic_abort_rejects_active_object_allocations_without_object_table() {
    clear_current_thread_transaction_for_test();
    let mut objects = ObjectTable::default();
    let allocated = objects.allocate_struct(vec![ObjectValue::I32(99)]).unwrap();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    state.record_allocated_object(allocated).unwrap();
    let error = state.abort().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("object-aware cleanup for allocated objects"),
        "{error:?}"
    );
    assert!(state.active_transaction().is_some());

    state.abort_allocated_objects(&mut objects).unwrap();
    assert_eq!(current_thread_transaction_for_test(), None);
    assert!(objects.kind(allocated).is_err());
    clear_current_thread_transaction_for_test();
}

#[test]
fn generic_abort_transaction_rejects_suspended_object_allocations_without_object_table() {
    clear_current_thread_transaction_for_test();
    let mut objects = ObjectTable::default();
    let allocated = objects.allocate_struct(vec![ObjectValue::I32(99)]).unwrap();
    let mut state = TransactionState::default();
    let transaction = TransactionId::from_raw(7);

    state.enter_transaction(transaction).unwrap();
    state.record_allocated_object(allocated).unwrap();
    state.restore_transaction(None).unwrap();

    let error = state.abort_transaction(transaction).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("object-aware cleanup for allocated objects"),
        "{error:?}"
    );
    assert!(state.transaction_is_open(transaction));

    state
        .abort_transaction_allocated_objects(&mut objects, transaction)
        .unwrap();
    assert!(objects.kind(allocated).is_err());
    assert!(!state.transaction_is_open(transaction));
    assert_eq!(current_thread_transaction_for_test(), None);
    clear_current_thread_transaction_for_test();
}

#[test]
fn higher_transaction_id_cannot_write_lower_owned_object() {
    clear_current_thread_transaction_for_test();
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x6602, vec![ObjectValue::I32(1)])
        .unwrap();
    let mut state = TransactionState::default();
    let lower = TransactionId::from_raw(1);
    let higher = TransactionId::from_raw(100_001);

    state.enter_transaction(lower).unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(11))
        .unwrap();
    state.restore_transaction(None).unwrap();

    state.enter_transaction(higher).unwrap();
    assert!(state.transaction_is_open(lower));
    assert!(state.transaction_is_open(higher));
    if transaction_cc_is_ownerless_multiwriter() {
        state.acquire_object_write(&mut objects, object).unwrap();
        assert!(state.owns_object_write(object));
    } else {
        let error = state
            .acquire_object_write(&mut objects, object)
            .unwrap_err();
        // Wound-wait makes the younger requester wait; on this thread that
        // is an abort ("would wait").
        assert!(
            error.to_string().contains("transaction write conflict")
                || (super::concurrency::SELECTED_POLICY_WAITS
                    && error.to_string().contains("transaction conflict would wait")),
            "{error:?}"
        );
        assert!(!state.owns_object_write(object));
    }

    state.abort().unwrap();
    assert_eq!(current_thread_transaction_for_test(), None);
    state.restore_transaction(Some(lower)).unwrap();
    assert!(state.owns_object_write(object));
    assert_eq!(
        state.read_struct_field(&mut objects, object, 0).unwrap(),
        ObjectValue::I32(11)
    );

    state.abort().unwrap();
    assert_eq!(current_thread_transaction_for_test(), None);
    clear_current_thread_transaction_for_test();
}

#[test]
fn aborting_suspended_transaction_releases_only_its_locks() {
    let mut state = TransactionState::default();
    let first = TransactionId::from_raw(11);
    let second = TransactionId::from_raw(22);

    state.enter_transaction(first).unwrap();
    state
        .acquire_memory_granule_write(0, 0, vec![0xaa; TMEMORY_GRANULE_SIZE])
        .unwrap();
    state.enter_transaction(second).unwrap();
    state
        .acquire_memory_granule_write(0, 1, vec![0xbb; TMEMORY_GRANULE_SIZE])
        .unwrap();

    if <super::visibility::SelectedVisibility as super::visibility::Visibility>::MULTIVERSION
        || transaction_cc_is_ownerless_multiwriter()
    {
        state.acquire_memory_granule_read(0, 0).unwrap();
    } else {
        let conflict = state.acquire_memory_granule_read(0, 0).unwrap_err();
        assert!(
            conflict.to_string().contains("transaction read conflict")
                || (super::concurrency::SELECTED_POLICY_WAITS
                    && conflict.to_string().contains("transaction conflict would wait")),
            "{conflict:?}"
        );
    }

    assert!(state.abort_transaction(first).unwrap());
    state.acquire_memory_granule_read(0, 0).unwrap();
    assert!(state.owns_memory_granule_write(0, 1));
    assert!(!state.abort_transaction(first).unwrap());
}

#[test]
fn fail_drops_staged_records() {
    let mut state = TransactionState::default();
    state.begin().unwrap();
    state.stage_memory_size(0, 9).unwrap();

    state.fail().unwrap();

    assert_eq!(state.active_transaction(), None);
}

#[test]
fn duplicate_global_write_updates_latest_staged_value() {
    let mut state = TransactionState::default();
    state.begin().unwrap();

    assert!(state.stage_global(3, GlobalSnapshot::I64(11)).unwrap());
    assert!(!state.stage_global(3, GlobalSnapshot::I64(22)).unwrap());

    let mut applied = Vec::new();
    state
        .commit_with(|record| {
            applied.push(record.clone());
            Ok(())
        })
        .unwrap();

    assert_eq!(
        applied,
        [StagedRecord::Global {
            owner_instance: None,
            global_index: 3,
            value: GlobalSnapshot::I64(22)
        }]
    );
}

#[test]
fn owner_instance_zero_does_not_alias_ownerless_globals() {
    let mut state = TransactionState::default();
    let owner0 = InstanceId::from_u32(0);
    state.begin().unwrap();

    assert!(
        state
            .stage_global_owned(None, 0, GlobalSnapshot::I32(1))
            .unwrap()
    );
    assert!(
        state
            .stage_global_owned(Some(owner0), 0, GlobalSnapshot::I32(2))
            .unwrap()
    );

    assert_eq!(
        state.staged_global_owned(None, 0),
        Some(GlobalSnapshot::I32(1))
    );
    assert_eq!(
        state.staged_global_owned(Some(owner0), 0),
        Some(GlobalSnapshot::I32(2))
    );

    let records = state.staged_records().unwrap();
    assert!(records.contains(&StagedRecord::Global {
        owner_instance: None,
        global_index: 0,
        value: GlobalSnapshot::I32(1),
    }));
    assert!(records.contains(&StagedRecord::Global {
        owner_instance: Some(owner0),
        global_index: 0,
        value: GlobalSnapshot::I32(2),
    }));
    assert_eq!(
        records
            .iter()
            .filter(|record| matches!(
                record,
                StagedRecord::Global {
                    global_index: 0,
                    ..
                }
            ))
            .count(),
        2
    );
}

#[test]
fn owner_instance_zero_does_not_alias_ownerless_memory_granules() {
    let mut state = TransactionState::default();
    let owner0 = InstanceId::from_u32(0);
    let ownerless_bytes = vec![0x11; TMEMORY_GRANULE_SIZE];
    let owner0_bytes = vec![0x22; TMEMORY_GRANULE_SIZE];
    state.begin().unwrap();

    assert!(
        state
            .stage_memory_granule(0, 0, ownerless_bytes.clone())
            .unwrap()
    );
    assert!(
        state
            .acquire_memory_granule_write_owned(Some(owner0), 0, 0, owner0_bytes.clone())
            .unwrap()
    );

    let records = state.staged_records().unwrap();
    assert!(records.contains(&StagedRecord::MemoryGranule {
        owner_instance: None,
        memory_index: 0,
        granule_index: 0,
        bytes: ownerless_bytes,
    }));
    assert!(records.contains(&StagedRecord::MemoryGranule {
        owner_instance: Some(owner0),
        memory_index: 0,
        granule_index: 0,
        bytes: owner0_bytes,
    }));
    assert_eq!(
        records
            .iter()
            .filter(|record| matches!(
                record,
                StagedRecord::MemoryGranule {
                    memory_index: 0,
                    granule_index: 0,
                    ..
                }
            ))
            .count(),
        2
    );
}

#[test]
fn owner_instance_zero_does_not_alias_ownerless_memory_sizes() {
    let mut state = TransactionState::default();
    let owner0 = InstanceId::from_u32(0);
    state.begin().unwrap();

    assert!(state.stage_memory_size_owned(None, 0, 1).unwrap());
    assert!(state.stage_memory_size_owned(Some(owner0), 0, 2).unwrap());

    let records = state.staged_records().unwrap();
    assert!(records.contains(&StagedRecord::MemorySize {
        owner_instance: None,
        memory_index: 0,
        new_pages: 1,
    }));
    assert!(records.contains(&StagedRecord::MemorySize {
        owner_instance: Some(owner0),
        memory_index: 0,
        new_pages: 2,
    }));
    assert_eq!(
        records
            .iter()
            .filter(|record| matches!(
                record,
                StagedRecord::MemorySize {
                    memory_index: 0,
                    ..
                }
            ))
            .count(),
        2
    );
}

#[test]
fn workspace_merges_staged_and_committed_granules_with_nonzero_backing_base() {
    let mut state = TransactionState::default();
    let owner0 = InstanceId::from_u32(0);
    let memory_index = 0;
    let backing_base = TMEMORY_GRANULE_SIZE as u64;
    let memory_len = TMEMORY_GRANULE_SIZE * 4;
    let committed: Vec<u8> = (0..TMEMORY_GRANULE_SIZE * 2)
        .map(|i| (i % 251) as u8)
        .collect();
    let addr = (TMEMORY_GRANULE_SIZE * 2 - 2) as u64;
    let staged = vec![0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff];
    let read_addr = addr - 2;
    let read_len = 10;
    state.begin().unwrap();

    state
        .stage_memory_write_owned_from_backing(
            Some(owner0),
            memory_index,
            addr,
            &staged,
            backing_base,
            &committed,
            memory_len,
        )
        .unwrap();

    let merged = state
        .read_memory_overlay_owned_from_backing(
            Some(owner0),
            memory_index,
            read_addr,
            read_len,
            backing_base,
            &committed,
            memory_len,
        )
        .unwrap();

    let read_start = read_addr as usize - backing_base as usize;
    let mut expected = committed[read_start..read_start + read_len].to_vec();
    let staged_offset = (addr - read_addr) as usize;
    expected[staged_offset..staged_offset + staged.len()].copy_from_slice(&staged);

    assert_eq!(merged, expected);
}

#[test]
fn granule_id_orders_by_object_space_and_index() {
    let mut ids = vec![
        GranuleId::TGlobal {
            volatile_owner: None,
            instance: None,
            global_index: 2,
        },
        GranuleId::TMemorySize {
            instance: None,
            memory_index: 4,
        },
        GranuleId::TMemory {
            instance: Some(2),
            memory_index: 0,
            granule_index: 0,
        },
        GranuleId::TMemory {
            instance: Some(1),
            memory_index: 7,
            granule_index: 3,
        },
        GranuleId::TGlobal {
            volatile_owner: None,
            instance: None,
            global_index: 1,
        },
        GranuleId::TMemorySize {
            instance: None,
            memory_index: 1,
        },
        GranuleId::TMemory {
            instance: Some(1),
            memory_index: 7,
            granule_index: 1,
        },
        GranuleId::Object {
            object_id: ObjectId { object_index: 2 },
        },
        GranuleId::Object {
            object_id: ObjectId { object_index: 1 },
        },
        GranuleId::TTableSize {
            instance: None,
            table_index: 3,
        },
        GranuleId::TTable {
            instance: Some(1),
            table_index: 2,
            granule_index: 0,
        },
    ];

    ids.sort();

    assert_eq!(
        ids,
        vec![
            GranuleId::TMemory {
                instance: Some(1),
                memory_index: 7,
                granule_index: 1,
            },
            GranuleId::TMemory {
                instance: Some(1),
                memory_index: 7,
                granule_index: 3,
            },
            GranuleId::TMemory {
                instance: Some(2),
                memory_index: 0,
                granule_index: 0,
            },
            GranuleId::TMemorySize {
                instance: None,
                memory_index: 1,
            },
            GranuleId::TMemorySize {
                instance: None,
                memory_index: 4,
            },
            GranuleId::TGlobal {
                volatile_owner: None,
                instance: None,
                global_index: 1,
            },
            GranuleId::TGlobal {
                volatile_owner: None,
                instance: None,
                global_index: 2,
            },
            GranuleId::TTable {
                instance: Some(1),
                table_index: 2,
                granule_index: 0,
            },
            GranuleId::TTableSize {
                instance: None,
                table_index: 3,
            },
            GranuleId::Object {
                object_id: ObjectId { object_index: 1 },
            },
            GranuleId::Object {
                object_id: ObjectId { object_index: 2 },
            },
        ]
    );
}

#[test]
fn workspace_merges_staged_and_committed_granules() {
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(7));
    let instance = 11;
    let memory_index = 3;
    let committed: Vec<u8> = (0..TMEMORY_GRANULE_SIZE * 3)
        .map(|i| (i % 251) as u8)
        .collect();

    state.stage_granule_for_test(
        GranuleId::TMemory {
            instance: Some(instance),
            memory_index,
            granule_index: 0,
        },
        vec![0xAA; TMEMORY_GRANULE_SIZE],
    );
    state.stage_granule_for_test(
        GranuleId::TMemory {
            instance: Some(instance),
            memory_index,
            granule_index: 2,
        },
        vec![0xCC; TMEMORY_GRANULE_SIZE],
    );

    let merged = state
        .read_tmemory_range_for_test(
            Some(instance),
            memory_index,
            (TMEMORY_GRANULE_SIZE - 2) as u64,
            TMEMORY_GRANULE_SIZE + 6,
            &committed,
        )
        .unwrap();

    let mut expected = vec![0xAA; 2];
    expected.extend_from_slice(&committed[TMEMORY_GRANULE_SIZE..TMEMORY_GRANULE_SIZE * 2]);
    expected.extend_from_slice(&[0xCC; 4]);

    assert_eq!(merged, expected);
}

#[test]
fn transaction_commit_copies_staged_granules_to_tmemory() {
    let mut tmemory = crate::runtime::vm::TMemory::new_vmemory(1).expect("tmemory");
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(7));

    state
        .stage_tmemory_write_for_test(0, 0, 4, &[9, 8, 7, 6], &tmemory)
        .expect("stage tmemory");
    state
        .commit_tmemory_for_test(&mut tmemory)
        .expect("commit tmemory");

    assert_eq!(
        tmemory.read_committed(4..8).expect("read committed"),
        vec![9, 8, 7, 6]
    );
}

#[test]
fn transaction_commit_uses_persistent_tmemory_undo_for_dax_pmem() {
    let mut tmemory =
        crate::runtime::vm::TMemory::new_with_backend_limits(TMemoryBackend::DaxPmem, 1, Some(1))
            .expect("tmemory");
    tmemory.commit_range(0, &[1, 2, 3, 4]).unwrap();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(12));

    state
        .stage_tmemory_write_for_test(0, 0, 4, &[9, 8, 7, 6], &tmemory)
        .expect("stage tmemory");
    state
        .commit_tmemory_for_test(&mut tmemory)
        .expect("commit tmemory");

    assert_eq!(
        tmemory.read_committed(4..8).expect("read committed"),
        vec![9, 8, 7, 6]
    );
    let entries = state.durable_log_entries_for_test(12);
    assert_eq!(entries.len(), 1);
    assert!(entries[0].tx_meta & 1 != 0);
    assert!(entries[0].validate_crc32());
}

#[test]
fn transaction_abort_discards_staged_tmemory_bytes() {
    let tmemory = crate::runtime::vm::TMemory::new_vmemory(1).expect("tmemory");
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(7));

    state
        .stage_tmemory_write_for_test(0, 0, 4, &[9, 8, 7, 6], &tmemory)
        .expect("stage tmemory");
    state.abort().expect("abort transaction");

    assert_eq!(
        tmemory.read_committed(4..8).expect("read committed"),
        vec![0, 0, 0, 0]
    );
}

#[test]
fn transaction_table_granules_follow_wizard_sixteen_element_chunks() {
    let owner = InstanceId::from_u32(2);

    assert_eq!(
        table_granule_id(Some(owner), 3, 0),
        GranuleId::TTable {
            instance: Some(2),
            table_index: 3,
            granule_index: 0,
        }
    );
    assert_eq!(
        table_granule_id(Some(owner), 3, 15),
        GranuleId::TTable {
            instance: Some(2),
            table_index: 3,
            granule_index: 0,
        }
    );
    assert_eq!(
        table_granule_id(Some(owner), 3, 16),
        GranuleId::TTable {
            instance: Some(2),
            table_index: 3,
            granule_index: 1,
        }
    );
}

#[test]
fn transaction_table_granule_acquisition_tracks_read_and_write_sets() {
    let mut state = TransactionState::default();
    let owner = InstanceId::from_u32(1);
    state.begin().unwrap();

    assert!(
        state
            .acquire_table_granule_read_owned(Some(owner), 2, 15, 4)
            .unwrap()
    );
    assert!(
        !state
            .acquire_table_granule_read_owned(Some(owner), 2, 8, 4)
            .unwrap()
    );
    assert!(state.owns_table_granule_read_owned(Some(owner), 2, 0));
    assert!(!state.owns_table_granule_write_owned(Some(owner), 2, 0));

    assert!(
        state
            .acquire_table_granule_write_owned(Some(owner), 2, 16, 7)
            .unwrap()
    );
    assert!(state.owns_table_granule_read_owned(Some(owner), 2, 1));
    assert!(state.owns_table_granule_write_owned(Some(owner), 2, 1));
}

#[test]
fn transaction_table_size_granule_is_separate_from_element_granules() {
    let mut state = TransactionState::default();
    let owner = InstanceId::from_u32(1);
    state.begin().unwrap();

    assert!(
        state
            .acquire_table_size_read_owned(Some(owner), 2, 11)
            .unwrap()
    );
    assert!(state.owns_table_size_read_owned(Some(owner), 2));
    assert!(!state.owns_table_granule_read_owned(Some(owner), 2, 0));

    assert!(
        state
            .acquire_table_size_write_owned(Some(owner), 2, 11)
            .unwrap()
    );
    assert!(state.owns_table_size_write_owned(Some(owner), 2));
    assert!(!state.owns_table_granule_write_owned(Some(owner), 2, 0));
}

#[test]
fn granule_permission_acquisition_tracks_all_granule_kinds() {
    let mut state = TransactionState::default();
    let owner = InstanceId::from_u32(1);
    let object = ObjectId { object_index: 9 };
    let other_object = ObjectId { object_index: 10 };
    let granules = [
        GranuleId::TMemory {
            instance: Some(1),
            memory_index: 0,
            granule_index: 2,
        },
        GranuleId::TMemorySize {
            instance: Some(1),
            memory_index: 0,
        },
        GranuleId::TGlobal {
            volatile_owner: None,
            instance: Some(1),
            global_index: 3,
        },
        GranuleId::TTable {
            instance: Some(1),
            table_index: 4,
            granule_index: 5,
        },
        GranuleId::TTableSize {
            instance: Some(1),
            table_index: 4,
        },
        GranuleId::Object { object_id: object },
        GranuleId::Object {
            object_id: other_object,
        },
    ];

    state.begin().unwrap();

    for granule in granules {
        assert!(state.acquire_granule_read(granule, 7).unwrap());
        assert!(!state.acquire_granule_read(granule, 7).unwrap());
        assert!(state.owns_granule_read(granule));
        assert!(!state.owns_granule_write(granule));

        assert!(state.acquire_granule_write(granule, 7).unwrap());
        assert!(!state.acquire_granule_write(granule, 7).unwrap());
        assert!(state.owns_granule_read(granule));
        assert!(state.owns_granule_write(granule));
    }

    assert!(state.owns_memory_granule_write_owned(Some(owner), 0, 2));
    assert!(state.owns_table_granule_write_owned(Some(owner), 4, 5));
    assert!(state.owns_table_size_write_owned(Some(owner), 4));
}

#[test]
fn stage_global_acquires_tglobal_write_permission() {
    let mut state = TransactionState::default();
    let owner = InstanceId::from_u32(3);
    let granule = GranuleId::TGlobal {
        volatile_owner: None,
        instance: Some(3),
        global_index: 1,
    };

    state.begin().unwrap();

    state
        .stage_global_owned(Some(owner), 1, GlobalSnapshot::I32(42))
        .unwrap();

    assert!(state.owns_granule_read(granule));
    assert!(state.owns_granule_write(granule));
}

#[test]
fn tref_cast_acquires_object_permission_for_transaction_handles() {
    let mut objects = ObjectTable::default();
    let struct_object = objects
        .allocate_persistent_struct_for_gc_ref(0x11, vec![ObjectValue::I32(7)])
        .unwrap();
    let array_object = objects
        .allocate_persistent_array_for_gc_ref(0x22, vec![ObjectValue::I32(9)])
        .unwrap();
    let struct_handle = objects
        .transaction_ref_handle_for_object_id(struct_object)
        .unwrap();
    let array_handle = objects
        .transaction_ref_handle_for_object_id(array_object)
        .unwrap();
    let mut state = TransactionState::default();

    state.begin().unwrap();

    assert!(
        state
            .acquire_tref_read_for_transaction_ref_handle(
                &mut objects,
                transaction_volatile_ref_for_test(struct_handle)
            )
            .unwrap()
    );
    assert!(state.owns_object_read(struct_object));
    assert!(!state.owns_object_write(struct_object));

    assert!(
        state
            .acquire_tref_write_for_transaction_ref_handle(
                &mut objects,
                transaction_volatile_ref_for_test(array_handle)
            )
            .unwrap()
    );
    assert!(state.owns_object_read(array_object));
    assert!(state.owns_object_write(array_object));
}

#[test]
fn tref_cast_ignores_null_and_unknown_refs_without_granting_access() {
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x11, vec![ObjectValue::I32(7)])
        .unwrap();
    let mut state = TransactionState::default();

    state.begin().unwrap();

    assert!(
        !state
            .acquire_tref_read_for_transaction_ref_handle(&mut objects, 0)
            .unwrap()
    );
    assert!(
        !state
            .acquire_tref_write_for_transaction_ref_handle(&mut objects, 0x99)
            .unwrap()
    );
    assert!(!state.owns_object_read(object));
    assert!(!state.owns_object_write(object));
}

#[test]
fn tref_cast_does_not_lock_ordinary_gc_bridge_refs_without_handle() {
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_struct_for_gc_ref(0x11, vec![ObjectValue::I32(7)])
        .unwrap();
    let mut state = TransactionState::default();

    state.begin().unwrap();

    assert!(!objects.is_persistent(object).unwrap());
    assert!(
        !state
            .acquire_tref_read_for_transaction_ref_handle(&mut objects, 0x11)
            .unwrap()
    );
    assert!(
        !state
            .acquire_tref_write_for_transaction_ref_handle(&mut objects, 0x11)
            .unwrap()
    );
    assert!(!state.owns_object_read(object));
    assert!(!state.owns_object_write(object));
    assert_eq!(
        state.read_struct_field(&mut objects, object, 0).unwrap(),
        ObjectValue::I32(7)
    );
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(8))
        .unwrap();
}

#[test]
fn object_payload_access_requires_prior_tref_permission() {
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x11, vec![ObjectValue::I32(7)])
        .unwrap();
    let handle = objects
        .transaction_ref_handle_for_object_id(object)
        .unwrap();
    let mut state = TransactionState::default();

    state.begin().unwrap();

    let error = state
        .read_struct_field(&mut objects, object, 0)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("transactional object read permission was not acquired")
    );

    state
        .acquire_tref_read_for_transaction_ref_handle(
            &mut objects,
            transaction_volatile_ref_for_test(handle),
        )
        .unwrap();
    assert_eq!(
        state.read_struct_field(&mut objects, object, 0).unwrap(),
        ObjectValue::I32(7)
    );

    let error = state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(8))
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("transactional object write permission was not acquired")
    );

    state
        .acquire_tref_write_for_transaction_ref_handle(
            &mut objects,
            transaction_volatile_ref_for_test(handle),
        )
        .unwrap();
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(8))
        .unwrap();
    assert_eq!(
        state.read_struct_field(&mut objects, object, 0).unwrap(),
        ObjectValue::I32(8)
    );
}

#[test]
fn object_table_allocates_dense_stable_ids_and_reuses_freed_slots() {
    let mut objects = ObjectTable::default();

    let first = objects.allocate(ObjectKind::Struct).unwrap();
    let second = objects.allocate(ObjectKind::Array).unwrap();

    assert_eq!(first, ObjectId { object_index: 0 });
    assert_eq!(second, ObjectId { object_index: 1 });
    assert_eq!(objects.live_count(), 2);
    assert_eq!(objects.slot_count(), 2);
    assert_eq!(objects.kind(first).unwrap(), ObjectKind::Struct);
    assert_eq!(objects.kind(second).unwrap(), ObjectKind::Array);

    let second_version = objects.version(second).unwrap();
    assert!(objects.free(second).unwrap());
    assert_eq!(objects.live_count(), 1);
    assert_eq!(objects.slot_count(), 2);
    assert!(objects.kind(second).is_err());

    let reused = objects.allocate(ObjectKind::Struct).unwrap();

    assert_eq!(reused, second);
    assert_eq!(objects.live_count(), 2);
    assert_eq!(objects.slot_count(), 2);
    assert!(objects.version(reused).unwrap() > second_version);
    assert_eq!(objects.kind(reused).unwrap(), ObjectKind::Struct);
}

#[test]
fn object_table_default_registers_builtin_scalar_type_layouts() {
    let objects = ObjectTable::default();

    assert_eq!(
        objects
            .require_type_layout(type_layout::TypeLayoutId::BUILTIN_I31)
            .unwrap()
            .kind(),
        type_layout::PersistentTypeKind::I31
    );
    assert_eq!(
        objects
            .require_type_layout(type_layout::TypeLayoutId::BUILTIN_EXTERN)
            .unwrap()
            .kind(),
        type_layout::PersistentTypeKind::Extern
    );
    assert_eq!(
        objects
            .require_type_layout(type_layout::TypeLayoutId::BUILTIN_FUNC)
            .unwrap()
            .kind(),
        type_layout::PersistentTypeKind::Func
    );
}

#[test]
fn wasmtime_type_layout_mapping_struct_same_shape_keeps_fingerprint_across_type_indices() {
    let fields = vec![
        WasmtimePersistentFieldLayout {
            field_index: 0,
            field_offset: 0,
            value_size: 20,
            is_object_ref: false,
        },
        WasmtimePersistentFieldLayout {
            field_index: 1,
            field_offset: 20,
            value_size: 20,
            is_object_ref: true,
        },
    ];
    let mut objects = ObjectTable::default();
    let first_id = objects
        .persistent_type_layout_id_for_wasmtime_key(
            11,
            27,
            PersistentTypeKind::Struct,
            0xfeed_0000_0000_0001,
        )
        .unwrap();
    let second_id = objects
        .persistent_type_layout_id_for_wasmtime_key(
            11,
            28,
            PersistentTypeKind::Struct,
            0xfeed_0000_0000_0001,
        )
        .unwrap();

    let first = persistent_layout_for_wasmtime_struct_type(first_id, 40, &fields).unwrap();
    let second = persistent_layout_for_wasmtime_struct_type(second_id, 40, &fields).unwrap();

    assert_ne!(first.id(), second.id());
    assert_eq!(first.fingerprint(), second.fingerprint());
}

#[test]
fn wasmtime_type_layout_mapping_struct_ref_map_changes_fingerprint() {
    let mut objects = ObjectTable::default();
    let layout_id = objects
        .persistent_type_layout_id_for_wasmtime_key(
            12,
            28,
            PersistentTypeKind::Struct,
            0xfeed_0000_0000_0002,
        )
        .unwrap();
    let scalar_then_ref = persistent_layout_for_wasmtime_struct_type(
        layout_id,
        40,
        &[
            WasmtimePersistentFieldLayout {
                field_index: 0,
                field_offset: 0,
                value_size: 20,
                is_object_ref: false,
            },
            WasmtimePersistentFieldLayout {
                field_index: 1,
                field_offset: 20,
                value_size: 20,
                is_object_ref: true,
            },
        ],
    )
    .unwrap();
    let ref_then_scalar = persistent_layout_for_wasmtime_struct_type(
        layout_id,
        40,
        &[
            WasmtimePersistentFieldLayout {
                field_index: 0,
                field_offset: 0,
                value_size: 20,
                is_object_ref: true,
            },
            WasmtimePersistentFieldLayout {
                field_index: 1,
                field_offset: 20,
                value_size: 20,
                is_object_ref: false,
            },
        ],
    )
    .unwrap();

    assert_ne!(scalar_then_ref.fingerprint(), ref_then_scalar.fingerprint());
}

#[test]
fn wasmtime_type_layout_mapping_struct_uses_descriptor_ref_map_not_payload_values() {
    let mut objects = ObjectTable::default();
    let namespace = 13;
    let field_layouts = vec![
        WasmtimePersistentFieldLayout {
            field_index: 0,
            field_offset: 0,
            value_size: 4,
            is_object_ref: false,
        },
        WasmtimePersistentFieldLayout {
            field_index: 1,
            field_offset: 20,
            value_size: 20,
            is_object_ref: true,
        },
    ];

    let object = objects
        .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_layout_namespace(
            0x131,
            namespace,
            29,
            field_layouts.clone(),
            vec![ObjectValue::I32(1), ObjectValue::I64(2)],
        )
        .unwrap();
    let layout_id = objects.live_slot(object).unwrap().type_layout_id;
    let layout = objects
        .require_type_layout(type_layout::TypeLayoutId::new(layout_id).unwrap())
        .unwrap();

    assert_eq!(
        layout,
        &persistent_layout_for_wasmtime_struct_type(
            type_layout::TypeLayoutId::new(layout_id).unwrap(),
            40,
            &field_layouts,
        )
        .unwrap()
    );
}

#[test]
fn wasmtime_type_layout_mapping_namespace_avoids_local_type_index_collisions() {
    let mut objects = ObjectTable::default();
    let first = persistent_layout_for_wasmtime_struct_type(
        objects
            .persistent_type_layout_id_for_wasmtime_key(
                21,
                7,
                PersistentTypeKind::Struct,
                0xfeed_0000_0000_0011,
            )
            .unwrap(),
        20,
        &[WasmtimePersistentFieldLayout {
            field_index: 0,
            field_offset: 0,
            value_size: 20,
            is_object_ref: false,
        }],
    )
    .unwrap();
    let second = persistent_layout_for_wasmtime_struct_type(
        objects
            .persistent_type_layout_id_for_wasmtime_key(
                22,
                7,
                PersistentTypeKind::Struct,
                0xfeed_0000_0000_0012,
            )
            .unwrap(),
        20,
        &[WasmtimePersistentFieldLayout {
            field_index: 0,
            field_offset: 0,
            value_size: 20,
            is_object_ref: true,
        }],
    )
    .unwrap();

    assert_ne!(first.id(), second.id());
    objects.register_type_layout(first).unwrap();
    objects.register_type_layout(second).unwrap();
}

#[test]
fn wasmtime_type_layout_mapping_large_namespace_and_type_index_reuses_same_id() {
    let mut objects = ObjectTable::default();
    let first = objects
        .persistent_type_layout_id_for_wasmtime_key(
            u32::MAX - 1,
            u32::MAX,
            PersistentTypeKind::Array,
            0xfeed_0000_0000_00ff,
        )
        .unwrap();
    let second = objects
        .persistent_type_layout_id_for_wasmtime_key(
            u32::MAX - 1,
            u32::MAX,
            PersistentTypeKind::Array,
            0xfeed_0000_0000_00ff,
        )
        .unwrap();

    assert_eq!(first, second);
    assert!(first.get() > TypeLayoutId::BUILTIN_FUNC.get());
}

#[test]
fn wasmtime_type_layout_mapping_reuses_recovered_layout_id_for_same_shape() {
    let mut recovered = TypeLayoutRegistry::default();
    let recovered_layout = persistent_layout_for_wasmtime_array_type(
        type_layout::TypeLayoutId::new(91).unwrap(),
        20,
        true,
    );
    recovered.insert(recovered_layout.clone()).unwrap();

    let mut objects = ObjectTable::default();
    objects.install_recovered_type_layouts(&recovered).unwrap();

    let reused_id = objects
        .persistent_type_layout_id_for_wasmtime_key(
            61,
            12,
            PersistentTypeKind::Array,
            recovered_layout.fingerprint(),
        )
        .unwrap();

    assert_eq!(reused_id, recovered_layout.id());
}

#[test]
fn wasmtime_type_layout_mapping_allocates_new_id_for_different_shape_after_recovery() {
    let mut recovered = TypeLayoutRegistry::default();
    let recovered_layout = persistent_layout_for_wasmtime_array_type(
        type_layout::TypeLayoutId::new(92).unwrap(),
        20,
        true,
    );
    recovered.insert(recovered_layout).unwrap();

    let mut objects = ObjectTable::default();
    objects.install_recovered_type_layouts(&recovered).unwrap();

    let new_id = objects
        .persistent_type_layout_id_for_wasmtime_key(
            62,
            13,
            PersistentTypeKind::Array,
            wasmtime_array_layout_fingerprint(20, false),
        )
        .unwrap();

    assert_ne!(new_id, type_layout::TypeLayoutId::new(92).unwrap());
    assert!(new_id.get() > 92);
}

#[test]
fn persistent_object_publication_struct_allocation_uses_wasmtime_layout_id() {
    let (durable_log, events) = TxDurableLog::recording_backend_for_test();
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(41), durable_log);
    let mut objects = ObjectTable::default();
    let namespace = 41;
    let expected_layout_id = objects
        .persistent_type_layout_id_for_wasmtime_key(
            namespace,
            44,
            PersistentTypeKind::Struct,
            wasmtime_struct_layout_fingerprint(
                60,
                &[
                    WasmtimePersistentFieldLayout {
                        field_index: 0,
                        field_offset: 0,
                        value_size: 20,
                        is_object_ref: false,
                    },
                    WasmtimePersistentFieldLayout {
                        field_index: 1,
                        field_offset: 20,
                        value_size: 20,
                        is_object_ref: true,
                    },
                    WasmtimePersistentFieldLayout {
                        field_index: 2,
                        field_offset: 40,
                        value_size: 20,
                        is_object_ref: true,
                    },
                ],
            )
            .unwrap(),
        )
        .unwrap();
    let expected_layout = persistent_layout_for_wasmtime_struct_type(
        expected_layout_id,
        60,
        &[
            WasmtimePersistentFieldLayout {
                field_index: 0,
                field_offset: 0,
                value_size: 20,
                is_object_ref: false,
            },
            WasmtimePersistentFieldLayout {
                field_index: 1,
                field_offset: 20,
                value_size: 20,
                is_object_ref: true,
            },
            WasmtimePersistentFieldLayout {
                field_index: 2,
                field_offset: 40,
                value_size: 20,
                is_object_ref: true,
            },
        ],
    )
    .unwrap();
    let first = objects
        .allocate_persistent_struct_for_gc_ref(0x443, vec![ObjectValue::I32(1)])
        .unwrap();
    let second = objects
        .allocate_persistent_struct_for_gc_ref(0x444, vec![ObjectValue::I32(2)])
        .unwrap();

    let object = objects
        .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
            0x441,
            namespace,
            44,
            vec![
                ObjectValue::I32(1),
                ObjectValue::Ref(Some(first)),
                ObjectValue::Ref(Some(second)),
            ],
        )
        .unwrap();
    let second_object = objects
        .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
            0x442,
            namespace,
            44,
            vec![
                ObjectValue::I32(9),
                ObjectValue::Ref(Some(second)),
                ObjectValue::Ref(Some(first)),
            ],
        )
        .unwrap();
    let handle = objects.current_record_handle_for_test(object).unwrap();
    let header = objects.heap.header(handle).unwrap();

    assert_eq!(
        objects.live_slot(object).unwrap().type_layout_id,
        expected_layout.id().get()
    );
    assert_eq!(
        objects.live_slot(second_object).unwrap().type_layout_id,
        expected_layout.id().get()
    );
    assert_ne!(
        expected_layout.id(),
        type_layout::TypeLayoutId::DEFAULT_STRUCT
    );
    assert_eq!(
        objects.require_type_layout(expected_layout.id()).unwrap(),
        &expected_layout
    );
    assert_eq!(header.type_layout_id, expected_layout.id().get());
    assert_eq!(
        objects.trace_object_ids(object).unwrap(),
        vec![first, second]
    );

    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(7))
        .unwrap();
    let mut publications = Vec::new();
    assert!(
        state
            .commit_object_payloads_into(&mut objects, &mut publications)
            .unwrap()
    );
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    state
        .publish_object_publications_before_commit(
            publication_stream,
            publication_txid,
            &objects,
            &publications,
        )
        .unwrap()
        .unwrap();

    let events = events.lock().unwrap().clone();
    let ensure_index = events
        .iter()
        .position(|event| {
            matches!(
                event,
                persist::RecordingBackendEvent::EnsureTypeLayout(id)
                    if *id == expected_layout.id().get()
            )
        })
        .unwrap();
    let data_index = events
        .iter()
        .position(|event| {
            matches!(
                event,
                persist::RecordingBackendEvent::AppendDataRecord(
                    persist::DurableDataStream::ObjectPublication
                )
            )
        })
        .unwrap();

    assert!(ensure_index < data_index);
}

#[test]
fn persistent_object_publication_array_allocation_uses_wasmtime_layout_id() {
    let (durable_log, events) = TxDurableLog::recording_backend_for_test();
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(42), durable_log);
    let mut objects = ObjectTable::default();
    let namespace = 42;
    let expected_layout_id = objects
        .persistent_type_layout_id_for_wasmtime_key(
            namespace,
            55,
            PersistentTypeKind::Array,
            wasmtime_array_layout_fingerprint(20, true),
        )
        .unwrap();
    let expected_layout = persistent_layout_for_wasmtime_array_type(expected_layout_id, 20, true);
    let first = objects
        .allocate_persistent_struct_for_gc_ref(0x553, vec![ObjectValue::I32(1)])
        .unwrap();
    let second = objects
        .allocate_persistent_struct_for_gc_ref(0x554, vec![ObjectValue::I32(2)])
        .unwrap();

    let object = objects
        .allocate_persistent_array_for_gc_ref_with_wasmtime_type_namespace(
            0x551,
            namespace,
            55,
            vec![
                ObjectValue::Ref(None),
                ObjectValue::Ref(Some(first)),
                ObjectValue::Ref(Some(second)),
            ],
        )
        .unwrap();
    let second_object = objects
        .allocate_persistent_array_for_gc_ref_with_wasmtime_type_namespace(
            0x552,
            namespace,
            55,
            vec![
                ObjectValue::Ref(Some(second)),
                ObjectValue::Ref(Some(first)),
            ],
        )
        .unwrap();
    let handle = objects.current_record_handle_for_test(object).unwrap();
    let header = objects.heap.header(handle).unwrap();

    assert_eq!(
        objects.live_slot(object).unwrap().type_layout_id,
        expected_layout.id().get()
    );
    assert_eq!(
        objects.live_slot(second_object).unwrap().type_layout_id,
        expected_layout.id().get()
    );
    assert_ne!(
        expected_layout.id(),
        type_layout::TypeLayoutId::DEFAULT_ARRAY
    );
    assert_eq!(
        objects.require_type_layout(expected_layout.id()).unwrap(),
        &expected_layout
    );
    assert_eq!(header.type_layout_id, expected_layout.id().get());
    assert_eq!(
        objects.trace_object_ids(object).unwrap(),
        vec![first, second]
    );

    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_array_element(&mut objects, object, 0, ObjectValue::Ref(Some(first)))
        .unwrap();
    let mut publications = Vec::new();
    assert!(
        state
            .commit_object_payloads_into(&mut objects, &mut publications)
            .unwrap()
    );
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    state
        .publish_object_publications_before_commit(
            publication_stream,
            publication_txid,
            &objects,
            &publications,
        )
        .unwrap()
        .unwrap();

    let events = events.lock().unwrap().clone();
    let ensure_index = events
        .iter()
        .position(|event| {
            matches!(
                event,
                persist::RecordingBackendEvent::EnsureTypeLayout(id)
                    if *id == expected_layout.id().get()
            )
        })
        .unwrap();
    let data_index = events
        .iter()
        .position(|event| {
            matches!(
                event,
                persist::RecordingBackendEvent::AppendDataRecord(
                    persist::DurableDataStream::ObjectPublication
                )
            )
        })
        .unwrap();

    assert!(ensure_index < data_index);
}

#[test]
fn wasmtime_type_layout_mapping_zero_length_array_preserves_ref_initializer_kind() {
    let mut objects = ObjectTable::default();
    let namespace = 43;
    let layout_id = objects
        .persistent_type_layout_id_for_wasmtime_key(
            namespace,
            56,
            PersistentTypeKind::Array,
            wasmtime_array_layout_fingerprint(20, true),
        )
        .unwrap();
    let first = ObjectId { object_index: 91 };
    let second = ObjectId { object_index: 92 };

    let empty = objects
        .allocate_persistent_array_for_gc_ref_with_wasmtime_type_and_initializer_namespace(
            0x561,
            namespace,
            56,
            ObjectValue::Ref(Some(first)),
            0,
        )
        .unwrap();
    let non_empty = objects
        .allocate_persistent_array_for_gc_ref_with_wasmtime_type_namespace(
            0x562,
            namespace,
            56,
            vec![ObjectValue::Ref(Some(second))],
        )
        .unwrap();

    let PersistentTypeLayout::Array { element_kind, .. } =
        objects.require_type_layout(layout_id).unwrap()
    else {
        panic!("expected array layout");
    };
    assert_eq!(*element_kind, TraceSlotKind::ObjectRef);
    assert_eq!(
        objects.live_slot(empty).unwrap().type_layout_id,
        layout_id.get()
    );
    assert_eq!(
        objects.live_slot(non_empty).unwrap().type_layout_id,
        layout_id.get()
    );
    assert_eq!(objects.trace_object_ids(non_empty).unwrap(), vec![second]);
}

#[test]
fn wasmtime_type_layout_mapping_empty_fixed_array_preserves_ref_element_kind() {
    let mut objects = ObjectTable::default();
    let namespace = 44;
    let layout_id = objects
        .persistent_type_layout_id_for_wasmtime_key(
            namespace,
            57,
            PersistentTypeKind::Array,
            wasmtime_array_layout_fingerprint(20, true),
        )
        .unwrap();

    let empty = objects
        .allocate_persistent_array_for_gc_ref_with_wasmtime_fixed_type_namespace(
            0x571,
            namespace,
            57,
            20,
            true,
            Vec::new(),
        )
        .unwrap();

    let PersistentTypeLayout::Array { element_kind, .. } =
        objects.require_type_layout(layout_id).unwrap()
    else {
        panic!("expected array layout");
    };
    assert_eq!(*element_kind, TraceSlotKind::ObjectRef);
    assert_eq!(
        objects.live_slot(empty).unwrap().type_layout_id,
        layout_id.get()
    );
}

#[test]
fn wasmtime_type_layout_mapping_empty_fixed_ref_array_is_compatible_with_later_non_empty_ref_allocation()
 {
    let mut objects = ObjectTable::default();
    let namespace = 45;
    let first = ObjectId { object_index: 101 };
    let second = ObjectId { object_index: 102 };
    let layout_id = objects
        .persistent_type_layout_id_for_wasmtime_key(
            namespace,
            58,
            PersistentTypeKind::Array,
            wasmtime_array_layout_fingerprint(20, true),
        )
        .unwrap();

    let empty = objects
        .allocate_persistent_array_for_gc_ref_with_wasmtime_fixed_type_namespace(
            0x581,
            namespace,
            58,
            20,
            true,
            Vec::new(),
        )
        .unwrap();
    let non_empty = objects
        .allocate_persistent_array_for_gc_ref_with_wasmtime_fixed_type_namespace(
            0x582,
            namespace,
            58,
            20,
            true,
            vec![
                ObjectValue::Ref(Some(first)),
                ObjectValue::Ref(Some(second)),
            ],
        )
        .unwrap();

    assert_eq!(
        objects.live_slot(empty).unwrap().type_layout_id,
        layout_id.get()
    );
    assert_eq!(
        objects.live_slot(non_empty).unwrap().type_layout_id,
        layout_id.get()
    );
    assert_eq!(
        objects.trace_object_ids(non_empty).unwrap(),
        vec![first, second]
    );
}

#[test]
fn wasmtime_type_layout_mapping_scalar_array_uses_descriptor_element_size() {
    let mut objects = ObjectTable::default();
    let namespace = 46;
    let layout_id = objects
        .persistent_type_layout_id_for_wasmtime_key(
            namespace,
            59,
            PersistentTypeKind::Array,
            wasmtime_array_layout_fingerprint(1, false),
        )
        .unwrap();

    let object = objects
        .allocate_persistent_array_for_gc_ref_with_wasmtime_fixed_type_namespace(
            0x591,
            namespace,
            59,
            1,
            false,
            vec![ObjectValue::I32(1), ObjectValue::I32(2)],
        )
        .unwrap();

    assert_eq!(
        objects.live_slot(object).unwrap().type_layout_id,
        layout_id.get()
    );
    assert_eq!(
        objects.require_type_layout(layout_id).unwrap(),
        &persistent_layout_for_wasmtime_array_type(layout_id, 1, false)
    );
}

#[test]
fn object_table_rejects_allocation_with_missing_struct_layout_id() {
    let mut objects = ObjectTable::default();

    let err = objects
        .allocate_payload_with_type_layout_id_for_test(
            ObjectPayload::Struct(vec![ObjectValue::I32(1)]),
            type_layout::TypeLayoutId::new(99).unwrap(),
        )
        .unwrap_err();

    assert!(err.to_string().contains("unknown persistent type layout"));
}

#[test]
fn object_table_allows_allocation_with_registered_struct_layout_id() {
    let mut objects = ObjectTable::default();
    let layout = type_layout::PersistentTypeLayout::Struct {
        id: type_layout::TypeLayoutId::new(101).unwrap(),
        fingerprint: 0x0101_0000_0000_0001,
        body_size: 16,
        fields: vec![type_layout::StructTraceField {
            field_index: 0,
            field_offset: 0,
            value_size: 8,
            kind: type_layout::TraceSlotKind::Scalar,
        }],
    };
    objects.register_type_layout(layout.clone()).unwrap();

    let object = objects
        .allocate_payload_with_type_layout_id_for_test(
            ObjectPayload::Struct(vec![ObjectValue::I32(1)]),
            layout.id(),
        )
        .unwrap();
    let handle = objects.current_record_handle_for_test(object).unwrap();
    let header = objects.heap.header(handle).unwrap();

    assert_eq!(
        objects.live_slot(object).unwrap().type_layout_id,
        layout.id().get()
    );
    assert_eq!(header.type_layout_id, layout.id().get());
}

#[test]
fn object_table_public_struct_and_array_allocations_use_nonzero_layout_ids() {
    let mut objects = ObjectTable::default();

    let struct_object = objects.allocate_struct(vec![ObjectValue::I32(1)]).unwrap();
    let array_object = objects.allocate_array(vec![ObjectValue::I32(2)]).unwrap();

    assert_ne!(
        objects.live_slot(struct_object).unwrap().type_layout_id,
        0,
        "struct allocation must not use layout id zero"
    );
    assert_ne!(
        objects.live_slot(array_object).unwrap().type_layout_id,
        0,
        "array allocation must not use layout id zero"
    );
}

#[test]
fn object_table_rejects_inline_value_kind_allocations() {
    let mut objects = ObjectTable::default();

    for kind in [ObjectKind::I31, ObjectKind::Extern, ObjectKind::Func] {
        let err = objects.allocate(kind).unwrap_err();
        assert!(
            err.to_string()
                .contains("durable values, not object-table payloads"),
            "{err:?}"
        );
    }
    assert_eq!(objects.live_count(), 0);
}

#[test]
fn live_bridge_object_id_for_raw_ref_or_func_rejects_unknown_function_ref_without_durable_identity()
{
    let mut objects = ObjectTable::default();
    let raw_ref = u64::from(u32::MAX) + 2;

    let err = objects
        .live_bridge_object_id_for_raw_ref_or_func(raw_ref)
        .unwrap_err();

    assert!(
        err.to_string().contains(
            "transactional function reference promotion requires durable function identity"
        ),
        "{err:?}"
    );
    assert_eq!(objects.live_count(), 0);
}

#[test]
fn object_table_granule_permissions_use_object_identity() {
    let mut objects = ObjectTable::default();
    let struct_object = objects.allocate(ObjectKind::Struct).unwrap();
    let array_object = objects.allocate(ObjectKind::Array).unwrap();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    let struct_granule = objects.granule_id(struct_object).unwrap();
    let array_granule = objects.granule_id(array_object).unwrap();
    assert!(matches!(
        struct_granule,
        GranuleId::VolatileObject { object_id, .. } if object_id == struct_object
    ));
    assert!(matches!(
        array_granule,
        GranuleId::VolatileObject { object_id, .. } if object_id == array_object
    ));

    assert!(
        state
            .acquire_object_read(&mut objects, struct_object)
            .unwrap()
    );
    assert!(state.owns_granule_read(struct_granule));
    assert!(!state.owns_granule_write(struct_granule));

    assert!(
        state
            .acquire_object_write(&mut objects, array_object)
            .unwrap()
    );
    assert!(state.owns_granule_read(array_granule));
    assert!(state.owns_granule_write(array_granule));

    state.abort().unwrap();

    assert!(!state.owns_granule_read(struct_granule));
    assert!(!state.owns_granule_write(array_granule));
}

#[test]
fn persistent_object_permissions_use_object_granule_identity() {
    let mut objects = ObjectTable::default();
    let struct_object = objects
        .allocate_persistent_struct_for_gc_ref(0x61, vec![ObjectValue::I32(7)])
        .unwrap();
    let array_object = objects
        .allocate_persistent_array_for_gc_ref(0x62, vec![ObjectValue::I32(9)])
        .unwrap();
    let mut state = TransactionState::default();

    state.begin().unwrap();

    assert!(
        state
            .acquire_object_read(&mut objects, struct_object)
            .unwrap()
    );
    assert!(state.owns_granule_read(GranuleId::Object {
        object_id: struct_object,
    }));
    assert!(!state.owns_granule_write(GranuleId::Object {
        object_id: struct_object,
    }));

    assert!(
        state
            .acquire_object_write(&mut objects, array_object)
            .unwrap()
    );
    assert!(state.owns_granule_read(GranuleId::Object {
        object_id: array_object,
    }));
    assert!(state.owns_granule_write(GranuleId::Object {
        object_id: array_object,
    }));
}

#[test]
fn persistent_object_ref_raw_encodes_null_and_object_ids() {
    let null = PersistentObjectRefRaw::from_optional_object_id(None).unwrap();
    assert_eq!(null.as_raw(), 0);
    assert_eq!(PersistentObjectRefRaw::from_raw(0).decode(), None);

    let object = ObjectId { object_index: 41 };
    let encoded = PersistentObjectRefRaw::from_optional_object_id(Some(object)).unwrap();
    assert_eq!(encoded.as_raw(), 42);
    assert_eq!(encoded.decode(), Some(object));

    let max_encodable_object = ObjectId {
        object_index: u64::MAX - 1,
    };
    let encoded =
        PersistentObjectRefRaw::from_optional_object_id(Some(max_encodable_object)).unwrap();
    assert_eq!(encoded.as_raw(), u64::MAX);
    assert_eq!(encoded.decode(), Some(max_encodable_object));
}

#[test]
fn persistent_object_ref_raw_rejects_ref_encoding_overflow() {
    let error = PersistentObjectRefRaw::from_optional_object_id(Some(ObjectId {
        object_index: u64::MAX,
    }))
    .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("object reference encoding overflow")
    );
}

#[test]
fn transaction_object_receiver_handles_reject_gc_bridge_and_durable_raw_refs() {
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x715, vec![ObjectValue::I32(7)])
        .unwrap();
    let durable_raw = PersistentObjectRefRaw::from_optional_object_id(Some(object))
        .unwrap()
        .as_raw();
    let handle = objects
        .transaction_ref_handle_for_object_id(object)
        .unwrap();

    assert_eq!(
        objects
            .object_id_for_transaction_ref_handle(handle)
            .unwrap(),
        object
    );

    let gc_bridge_error = objects
        .object_id_for_transaction_ref_handle(0x715)
        .unwrap_err();
    assert!(
        gc_bridge_error
            .to_string()
            .contains("unknown transaction object ref handle"),
        "{gc_bridge_error:?}"
    );

    if let Ok(raw) = u32::try_from(durable_raw) {
        let durable_raw_error = objects
            .object_id_for_transaction_ref_handle(raw)
            .unwrap_err();
        assert!(
            durable_raw_error
                .to_string()
                .contains("unknown transaction object ref handle"),
            "{durable_raw_error:?}"
        );
    }
}

#[test]
fn transaction_object_abi_layout_is_explicit() {
    assert_eq!(
        core::mem::size_of::<PersistentObjectRefRaw>(),
        core::mem::size_of::<u64>()
    );
    assert_eq!(
        core::mem::align_of::<PersistentObjectRefRaw>(),
        core::mem::align_of::<u64>()
    );
    assert_eq!(
        core::mem::size_of::<TransactionObjectRefRaw>(),
        core::mem::size_of::<u32>()
    );
    assert_eq!(
        core::mem::align_of::<TransactionObjectRefRaw>(),
        core::mem::align_of::<u32>()
    );
    assert_eq!(TransactionObjectRefRaw::from_raw(0).decode(), None);
    assert_eq!(core::mem::size_of::<ObjectValueAbi>(), 24);
    assert_eq!(
        core::mem::align_of::<ObjectValueAbi>(),
        core::mem::align_of::<u64>()
    );
    assert_eq!(OBJECT_VALUE_ABI_LIVE_REF_KIND_UNTYPED, 0);
    assert_eq!(OBJECT_VALUE_ABI_LIVE_REF_KIND_GC, 1);
    assert_eq!(OBJECT_VALUE_ABI_LIVE_REF_KIND_FUNC, 2);
    assert_eq!(OBJECT_VALUE_ABI_LIVE_REF_KIND_I31, 3);
    assert_eq!(OBJECT_VALUE_ABI_LIVE_REF_KIND_EXTERN, 4);
    assert_eq!(OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT, 5);
}

#[test]
fn transaction_object_abi_roundtrips_object_values() {
    let func = DurableFuncIdentity {
        module_fingerprint: 0x10_20_30_40_50_60_70_80,
        function_index: 7,
        type_layout_id: type_layout::TypeLayoutId::BUILTIN_FUNC,
    };
    let extern_ = DurableExternIdentity {
        namespace: 4,
        handle: 0xabc,
        type_layout_id: type_layout::TypeLayoutId::BUILTIN_EXTERN,
    };
    let values = [
        ObjectValue::I31(-17),
        ObjectValue::I32(-17),
        ObjectValue::I64(-18),
        ObjectValue::F32(0x7fc0_0001),
        ObjectValue::F64(0x7ff8_0000_0000_0001),
        ObjectValue::V128([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]),
        ObjectValue::Ref(None),
        ObjectValue::Ref(Some(ObjectId { object_index: 8 })),
        ObjectValue::FuncRef(func),
        ObjectValue::ExternRef(extern_),
    ];

    for value in values {
        let abi = ObjectValueAbi::from_object_value(&value).unwrap();
        assert_eq!(abi.to_object_value().unwrap(), value);
    }

    assert_eq!(
        ObjectValueAbi::from_object_value(&ObjectValue::Ref(Some(ObjectId { object_index: 8 })))
            .unwrap()
            .as_parts(),
        (OBJECT_VALUE_ABI_TAG_REF, 9, 0)
    );
    assert_eq!(
        ObjectValueAbi::from_object_value(&ObjectValue::V128([
            0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
        ]))
        .unwrap()
        .as_parts(),
        (
            OBJECT_VALUE_ABI_TAG_V128,
            0x0706_0504_0302_0100,
            0x0f0e_0d0c_0b0a_0908,
        )
    );
}

#[test]
fn persistent_object_value_abi_ref_uses_object_id_not_gc_ref_side_map() -> Result<()> {
    let object_id = ObjectId { object_index: 41 };
    let abi = ObjectValueAbi::from_object_value(&ObjectValue::Ref(Some(object_id)))?;

    assert_eq!(
        abi.as_parts(),
        (
            OBJECT_VALUE_ABI_TAG_REF,
            PersistentObjectRefRaw::from_optional_object_id(Some(object_id))?.as_raw(),
            0
        )
    );
    assert_eq!(abi.to_object_value()?, ObjectValue::Ref(Some(object_id)));
    Ok(())
}

#[test]
fn persistent_ref_abi_ignores_associated_live_gc_ref() -> Result<()> {
    let mut objects = ObjectTable::default();
    let object_id =
        objects.allocate_persistent_struct_for_gc_ref(0x710, vec![ObjectValue::I32(1)])?;

    assert_eq!(
        objects.known_object_id_for_live_gc_ref_bridge(0x710),
        Some(object_id)
    );
    assert_eq!(
        objects.persistent_ref_abi_for_object_id(object_id)?,
        (
            PersistentObjectRefRaw::from_optional_object_id(Some(object_id))?.as_raw(),
            OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT,
        )
    );
    assert_eq!(
        objects.live_bridge_ref_abi_for_object_id(object_id)?,
        (0x710, OBJECT_VALUE_ABI_LIVE_REF_KIND_GC)
    );
    Ok(())
}

#[test]
fn transaction_object_ref_handle_supports_full_width_object_id() -> Result<()> {
    let mut objects = ObjectTable::default();
    let object_id =
        objects.allocate_persistent_struct_for_gc_ref(0x711, vec![ObjectValue::I32(1)])?;
    let missing_full_width_object_id = ObjectId {
        object_index: u64::from(u32::MAX) + 1,
    };

    let durable_ref =
        PersistentObjectRefRaw::from_optional_object_id(Some(missing_full_width_object_id))?;
    assert!(durable_ref.as_raw() > u64::from(u32::MAX));

    let handle = objects.transaction_ref_handle_for_object_id(object_id)?;
    assert_ne!(handle, 0);
    assert_eq!(
        objects.object_id_for_transaction_ref_handle(handle)?,
        object_id
    );
    assert_eq!(
        objects.known_persistent_object_id_for_transaction_ref_handle(handle)?,
        Some(object_id)
    );
    assert_eq!(
        objects.transaction_ref_handle_for_object_id(object_id)?,
        handle
    );

    let error = objects
        .transaction_ref_handle_for_object_id(missing_full_width_object_id)
        .unwrap_err();
    assert!(error.to_string().contains("object table slot is not live"));
    Ok(())
}

#[test]
fn transaction_object_ref_handles_do_not_collide_with_live_gc_bridge_refs() -> Result<()> {
    let mut objects = ObjectTable::default();
    let gc_object = objects.allocate_persistent_struct_for_gc_ref(
        FIRST_TRANSACTION_OBJECT_REF_HANDLE,
        vec![ObjectValue::I32(1)],
    )?;
    let handle_object =
        objects.allocate_persistent_struct_for_gc_ref(0x712, vec![ObjectValue::I32(2)])?;

    assert_eq!(
        objects.object_id_for_live_gc_ref_bridge(FIRST_TRANSACTION_OBJECT_REF_HANDLE)?,
        gc_object
    );
    let handle = objects.transaction_ref_handle_for_object_id(handle_object)?;
    assert_ne!(handle, FIRST_TRANSACTION_OBJECT_REF_HANDLE);
    assert_eq!(
        objects.object_id_for_transaction_ref_handle(handle)?,
        handle_object
    );
    let live_count_before_collision = objects.live_count();

    let error = objects
        .allocate_struct_for_gc_ref(handle, vec![ObjectValue::I32(3)])
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("transactional object GC ref collides with transaction object handle")
    );
    assert_eq!(objects.live_count(), live_count_before_collision);

    let error = objects
        .allocate_persistent_struct_for_gc_ref(handle, vec![ObjectValue::I32(4)])
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("transactional object GC ref collides with transaction object handle")
    );
    assert_eq!(objects.live_count(), live_count_before_collision);

    let other_object =
        objects.allocate_persistent_struct_for_gc_ref(0x714, vec![ObjectValue::I32(3)])?;
    let error = objects
        .associate_live_gc_ref_for_transaction_bridge(handle, other_object)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("transactional object GC ref collides with transaction object handle")
    );
    Ok(())
}

#[test]
fn persistent_ref_abi_live_bridge_rejects_overflow() {
    let error = ObjectTable::persistent_ref_raw_for_live_bridge(ObjectId {
        object_index: u64::from(u32::MAX),
    })
    .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("persistent object ref does not fit live transaction ref bridge")
    );
}

#[test]
fn persistent_ref_abi_live_bridge_rejects_volatile_object_without_live_ref() -> Result<()> {
    let mut objects = ObjectTable::default();
    let object_id = objects.allocate_struct(vec![ObjectValue::I32(1)])?;

    let error = objects
        .live_bridge_ref_abi_for_object_id(object_id)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("persistent ref ABI requires a persistent object")
    );
    Ok(())
}

#[test]
fn persistent_object_value_abi_func_and_extern_use_durable_identities() -> Result<()> {
    let func = DurableFuncIdentity {
        module_fingerprint: 0x1234,
        function_index: 7,
        type_layout_id: TypeLayoutId::BUILTIN_FUNC,
    };
    let extern_ = DurableExternIdentity {
        namespace: 9,
        handle: 0xabc,
        type_layout_id: TypeLayoutId::BUILTIN_EXTERN,
    };

    assert_eq!(
        ObjectValueAbi::from_object_value(&ObjectValue::FuncRef(func))?.to_object_value()?,
        ObjectValue::FuncRef(func)
    );
    assert_eq!(
        ObjectValueAbi::from_object_value(&ObjectValue::ExternRef(extern_))?.to_object_value()?,
        ObjectValue::ExternRef(extern_)
    );
    Ok(())
}

#[test]
fn durable_func_and_extern_values_are_not_object_payloads() {
    assert!(ObjectPayload::default_for_kind(ObjectKind::Func).is_err());
    assert!(ObjectPayload::default_for_kind(ObjectKind::Extern).is_err());
}

#[test]
fn inline_i31_values_are_not_object_payloads() {
    assert!(ObjectPayload::default_for_kind(ObjectKind::I31).is_err());
}

#[test]
fn object_value_abi_func_extern_does_not_need_live_registry() -> Result<()> {
    let durable_refs = DurableReferenceRegistry::default();
    let func = DurableFuncIdentity {
        module_fingerprint: 0xfeed,
        function_index: 3,
        type_layout_id: TypeLayoutId::BUILTIN_FUNC,
    };
    let extern_ = DurableExternIdentity {
        namespace: 4,
        handle: 0xbeef,
        type_layout_id: TypeLayoutId::BUILTIN_EXTERN,
    };

    assert!(durable_refs.resolve_func_identity(func).is_none());
    assert!(durable_refs.resolve_extern_identity(extern_).is_none());
    assert_eq!(
        ObjectValueAbi::from_object_value(&ObjectValue::FuncRef(func))?.to_object_value()?,
        ObjectValue::FuncRef(func)
    );
    assert_eq!(
        ObjectValueAbi::from_object_value(&ObjectValue::ExternRef(extern_))?.to_object_value()?,
        ObjectValue::ExternRef(extern_)
    );
    Ok(())
}

#[test]
fn durable_func_extern_registry_hooks_rebind_live_refs_after_reopen() -> Result<()> {
    let engine = crate::Engine::default();
    let mut store = crate::Store::new(&engine, ());
    let func = crate::Func::wrap(&mut store, || {});
    let func_identity = DurableFuncIdentity {
        module_fingerprint: 0x5142_0000_0000_0001,
        function_index: 4,
        type_layout_id: TypeLayoutId::BUILTIN_FUNC,
    };
    let extern_identity = DurableExternIdentity {
        namespace: 0x5142,
        handle: 0x5142_0000_0000_0002,
        type_layout_id: TypeLayoutId::BUILTIN_EXTERN,
    };

    assert!(
        store
            .transaction_resolve_durable_func_ref_for_test(func_identity)?
            .is_none()
    );
    assert_eq!(
        store.transaction_resolve_durable_extern_ref_for_test(extern_identity),
        None
    );

    let external = crate::ExternRef::new(&mut store, 0x5142_u32)?;
    let raw_external = external.to_raw(&mut store)?;
    store.transaction_register_durable_func_ref_for_test(&func, func_identity)?;
    store.transaction_register_durable_extern_ref_for_test(raw_external, extern_identity)?;

    assert!(
        store
            .transaction_resolve_durable_func_ref_for_test(func_identity)?
            .is_some()
    );
    assert_eq!(
        store.transaction_resolve_durable_extern_ref_for_test(extern_identity),
        Some(raw_external)
    );
    Ok(())
}

#[test]
fn transaction_object_abi_rejects_unknown_and_noncanonical_values() {
    let error = ObjectValueAbi::from_parts(99, 0, 0).unwrap_err();
    assert!(error.to_string().contains("unknown object value ABI tag"));

    let error = ObjectValueAbi::from_parts(OBJECT_VALUE_ABI_TAG_I32, u64::from(u32::MAX) + 1, 0)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("non-canonical i32 object value ABI payload")
    );

    let error =
        ObjectValueAbi::from_parts(OBJECT_VALUE_ABI_TAG_I31, u64::from(I31Value::MASK) + 1, 0)
            .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("non-canonical i31 object value ABI payload")
    );

    let error = ObjectValueAbi::from_parts(OBJECT_VALUE_ABI_TAG_REF, 0, 1).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("non-canonical ref object value ABI payload")
    );
}

#[test]
fn object_payload_updates_are_copy_on_write_until_commit() {
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_struct(vec![ObjectValue::I32(1), ObjectValue::Ref(None)])
        .unwrap();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();
    assert_eq!(
        state.read_object_payload(&mut objects, object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(1), ObjectValue::Ref(None)])
    );
    state
        .stage_object_payload(
            &objects,
            object,
            ObjectPayload::Struct(vec![ObjectValue::I32(2), ObjectValue::Ref(None)]),
        )
        .unwrap();
    assert_eq!(
        state.read_object_payload(&mut objects, object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(2), ObjectValue::Ref(None)])
    );
    state.abort().unwrap();
    assert_eq!(
        objects.payload(object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(1), ObjectValue::Ref(None)])
    );

    state.begin().unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_object_payload(
            &objects,
            object,
            ObjectPayload::Struct(vec![ObjectValue::I32(3), ObjectValue::Ref(None)]),
        )
        .unwrap();
    assert!(state.commit_object_payloads(&mut objects).unwrap());
    state.complete_commit().unwrap();

    assert_eq!(
        objects.payload(object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(3), ObjectValue::Ref(None)])
    );
}

#[test]
fn transaction_state_publishes_committed_object_payload_to_file_backed_log() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tx-log.bin");
    let durable_log = TxDurableLog::create_file_backed(&path, 32).unwrap();
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(
            0x100,
            vec![ObjectValue::I32(1), ObjectValue::I64(2)],
        )
        .unwrap();
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(12), durable_log);

    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(9))
        .unwrap();
    let mut publications = Vec::new();
    assert!(
        state
            .commit_object_payloads_into(&mut objects, &mut publications)
            .unwrap()
    );
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    let marker = state
        .publish_object_publications_before_commit(
            publication_stream,
            publication_txid,
            &objects,
            &publications,
        )
        .unwrap()
        .unwrap();
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    state
        .publish_commit_lp(publication_stream, publication_txid, marker)
        .unwrap();
    drop(state);

    let recovered = TxDurableLog::recover_file_backed_for_test(&path).unwrap();
    assert_eq!(recovered.object_winners.len(), 1);
    assert_eq!(recovered.object_winners[0].object_id, object.object_index);
    assert_eq!(recovered.object_winners[0].version, 2);
}

#[test]
fn transaction_state_publish_commit_lp_retires_undo_chunk_once_on_success() {
    let (durable_log, events) = TxDurableLog::recording_backend_for_test();
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(17), durable_log);
    let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0029, 12, vec![1, 2, 3, 4]);

    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    let marker = state
        .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
        .unwrap();
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    state
        .publish_commit_lp(publication_stream, publication_txid, marker)
        .unwrap();

    assert!(
        !state
            .post_commit_linear_undo_chunks
            .contains_key(&publication_stream)
    );
    assert_eq!(
        count_retire_committed_linear_undo_attempts(
            &events.lock().unwrap(),
            marker.chunk_start_block
        ),
        1
    );
}

#[test]
fn transaction_state_publish_commit_lp_succeeds_when_post_lp_retirement_fails() {
    let (durable_log, events) = TxDurableLog::recording_backend_with_retire_failure_for_test();
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(18), durable_log);
    let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_002a, 13, vec![1, 2, 3, 4]);

    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    let marker = state
        .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
        .unwrap();
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    assert!(
        state
            .publish_commit_lp(publication_stream, publication_txid, marker)
            .is_ok()
    );
    state.complete_commit().unwrap();

    assert_eq!(
        post_commit_linear_undo_chunks_for_test(&state, publication_stream).unwrap(),
        vec![persist::LinearUndoChunkId::from_marker(marker)]
    );
    assert!(events.lock().unwrap().contains(
        &persist::RecordingBackendEvent::RetireCommittedLinearUndoChunk(marker.chunk_start_block)
    ));
    assert!(events.lock().unwrap().contains(
        &persist::RecordingBackendEvent::RetireCommittedLinearUndoChunkFailed(
            marker.chunk_start_block
        )
    ));
}

#[test]
fn deferred_undo_retirement_prevents_log_stream_reuse() {
    use std::thread;

    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let (durable_log, _) = TxDurableLog::recording_backend_with_retire_failures_for_test(3);
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(23), durable_log);
    state.set_shared_region_runtime(Some(runtime.clone()));
    let (stream_id, _) = state.durable_publication_ids().unwrap();
    let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0033, 5, vec![1, 3, 5, 7]);

    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    let marker = state
        .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
        .unwrap();
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    state
        .publish_commit_lp(publication_stream, publication_txid, marker)
        .unwrap();
    state.complete_commit().unwrap();
    let durable_log_identity = state.durable_log.cleanup_identity().clone();

    assert!(
        runtime
            .deferred_linear_undo_cleanup_for_stream(stream_id, &durable_log_identity)
            .unwrap()
            .is_some()
    );
    assert!(
        runtime
            .retired_log_segment_stream_ids_for_test()
            .unwrap()
            .contains(&stream_id)
    );

    let next_runtime = runtime.clone();
    let next_stream_id = thread::spawn(move || {
        let segment = next_runtime.current_thread_log_segment_for_test().unwrap();
        next_runtime
            .release_current_thread_log_segment_for_test()
            .unwrap();
        segment.stream_id()
    })
    .join()
    .unwrap();
    assert_ne!(next_stream_id, stream_id);

    state.retry_post_commit_linear_undo_retirement();
    assert!(
        runtime
            .deferred_linear_undo_cleanup_for_stream(stream_id, &durable_log_identity)
            .unwrap()
            .is_some()
    );
    state.retry_post_commit_linear_undo_retirement();
    assert!(
        runtime
            .deferred_linear_undo_cleanup_for_stream(stream_id, &durable_log_identity)
            .unwrap()
            .is_none()
    );

    let reclaimed_runtime = runtime.clone();
    let reclaimed_stream_id = thread::spawn(move || {
        let segment = reclaimed_runtime
            .current_thread_log_segment_for_test()
            .unwrap();
        reclaimed_runtime
            .release_current_thread_log_segment_for_test()
            .unwrap();
        segment.stream_id()
    })
    .join()
    .unwrap();
    assert!(reclaimed_stream_id > next_stream_id);
    assert!(
        !runtime
            .retired_log_segment_stream_ids_for_test()
            .unwrap()
            .contains(&stream_id)
    );
}

#[test]
fn completed_cleanup_before_stream_retirement_reclaims_on_release() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let stream_id = runtime
        .current_thread_log_segment_for_test()
        .unwrap()
        .stream_id();

    runtime.reclaim_retired_log_segment(stream_id).unwrap();
    runtime.retire_current_thread_log_segment().unwrap();

    assert!(
        runtime
            .retired_log_segment_stream_ids_for_test()
            .unwrap()
            .is_empty()
    );
    let reused = runtime
        .current_thread_log_segment_for_test()
        .unwrap()
        .stream_id();
    runtime
        .release_current_thread_log_segment_for_test()
        .unwrap();
    assert!(reused > stream_id);
}

#[test]
fn suspended_uncommitted_transaction_keeps_its_log_segment_assigned() {
    use std::thread;

    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let (durable_log, _) = TxDurableLog::recording_backend_for_test();
    let outer = TransactionId::from_raw(28);
    let inner = TransactionId::from_raw(29);
    let mut state = TransactionState::new_for_test_with_durable_log(outer, durable_log);
    state.set_shared_region_runtime(Some(runtime.clone()));
    let (outer_stream, _) = state.durable_publication_ids().unwrap();
    let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0036, 8, vec![1, 4, 9, 16]);
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    state
        .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
        .unwrap();

    assert_eq!(state.enter_transaction(inner).unwrap(), Some(outer));
    state.clear_active().unwrap();
    assert_eq!(runtime.thread_log_segment_count_for_test().unwrap(), 1);

    let other_runtime = runtime.clone();
    let other_stream = thread::spawn(move || {
        let stream = other_runtime
            .current_thread_log_segment_for_test()
            .unwrap()
            .stream_id();
        other_runtime
            .release_current_thread_log_segment_for_test()
            .unwrap();
        stream
    })
    .join()
    .unwrap();
    assert_ne!(other_stream, outer_stream);

    state.restore_transaction(Some(outer)).unwrap();
    state.abort().unwrap();
    assert_eq!(runtime.thread_log_segment_count_for_test().unwrap(), 0);
    assert!(runtime.next_durable_stream_id_for_test().unwrap() > other_stream.max(outer_stream));
}

#[test]
fn nested_durable_transactions_use_distinct_log_segments_and_undo_chunks() {
    clear_current_thread_transaction_for_test();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested-transaction-log.bin");
    let durable_log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    let runtime = TransactionRegionRuntime::new_for_test();
    let outer = TransactionId::from_raw(30);
    let inner = TransactionId::from_raw(31);
    let mut state = TransactionState::new_for_test_with_durable_log(outer, durable_log);
    state.set_shared_region_runtime(Some(runtime));

    let (outer_stream, outer_txid) = state.durable_publication_ids().unwrap();
    let outer_undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0037, 9, vec![1, 2, 3, 4]);
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    assert_eq!(
        (publication_stream, publication_txid),
        (outer_stream, outer_txid)
    );
    let outer_marker = state
        .publish_tmemory_undo_before_in_place_write(
            publication_stream,
            publication_txid,
            &outer_undo,
        )
        .unwrap();

    assert_eq!(state.enter_transaction(inner).unwrap(), Some(outer));
    let (inner_stream, inner_txid) = state.durable_publication_ids().unwrap();
    assert_ne!(inner_stream, outer_stream);
    let inner_undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0038, 10, vec![5, 6, 7, 8]);
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    assert_eq!(
        (publication_stream, publication_txid),
        (inner_stream, inner_txid)
    );
    let inner_marker = state
        .publish_tmemory_undo_before_in_place_write(
            publication_stream,
            publication_txid,
            &inner_undo,
        )
        .unwrap();
    assert_ne!(
        inner_marker.chunk_start_block,
        outer_marker.chunk_start_block
    );
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    assert_eq!(
        (publication_stream, publication_txid),
        (inner_stream, inner_txid)
    );
    state
        .publish_commit_lp(publication_stream, publication_txid, inner_marker)
        .unwrap();
    state.complete_commit().unwrap();

    state.restore_transaction(Some(outer)).unwrap();
    state.abort().unwrap();
    drop(state);

    let recovered = TxDurableLog::recover_file_backed_for_test(&path).unwrap();
    assert_eq!(recovered.tmemory_undo_rollbacks.len(), 1);
    assert_eq!(
        recovered.tmemory_undo_rollbacks[0].old_granule_bytes,
        outer_undo.old_granule_bytes
    );
}

#[test]
fn same_thread_transaction_states_receive_distinct_log_segment_leases() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let mut first = TransactionState::new_for_test(TransactionId::from_raw(32));
    first.set_shared_region_runtime(Some(runtime.clone()));
    let (first_stream, _) = first.durable_publication_ids().unwrap();

    let mut second = TransactionState::new_for_test(TransactionId::from_raw(33));
    second.set_shared_region_runtime(Some(runtime.clone()));
    let (second_stream, _) = second.durable_publication_ids().unwrap();

    assert_ne!(first_stream, second_stream);
    assert_eq!(runtime.thread_log_segment_count_for_test().unwrap(), 2);
    drop(first);
    assert_eq!(runtime.thread_log_segment_count_for_test().unwrap(), 1);
    drop(second);
    assert_eq!(runtime.thread_log_segment_count_for_test().unwrap(), 0);
    assert_eq!(
        runtime.next_durable_stream_id_for_test().unwrap(),
        first_stream.max(second_stream) + 1
    );
}

#[test]
fn dropping_dirty_state_retires_its_log_segment_lease() {
    use std::thread;

    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let (durable_log, _) = TxDurableLog::recording_backend_for_test();
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(34), durable_log);
    state.set_shared_region_runtime(Some(runtime.clone()));
    let (stream_id, txid) = state.durable_publication_ids().unwrap();
    let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0039, 11, vec![8, 6, 7, 5]);
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    assert_eq!((publication_stream, publication_txid), (stream_id, txid));
    state
        .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
        .unwrap();

    drop(state);
    assert_eq!(runtime.thread_log_segment_count_for_test().unwrap(), 0);
    assert!(
        runtime
            .retired_log_segment_stream_ids_for_test()
            .unwrap()
            .contains(&stream_id)
    );

    let next_runtime = runtime.clone();
    let next_stream = thread::spawn(move || {
        let segment = next_runtime.current_thread_log_segment_for_test().unwrap();
        next_runtime
            .release_current_thread_log_segment_for_test()
            .unwrap();
        segment.stream_id()
    })
    .join()
    .unwrap();
    assert_ne!(next_stream, stream_id);
}

#[test]
fn pending_cleanup_prevents_shared_storage_reconfiguration() {
    let dir = tempfile::tempdir().unwrap();
    let first_tmemory = dir.path().join("first-tmemory.bin");
    let first_log = dir.path().join("first-log.bin");
    let second_tmemory = dir.path().join("second-tmemory.bin");
    let second_log = dir.path().join("second-log.bin");
    let runtime =
        TransactionRegionRuntime::create_file_backed_for_test(&first_tmemory, &first_log, 64)
            .unwrap();
    let shared = runtime
        .shared_file_backed_storage()
        .unwrap()
        .expect("shared file-backed storage config");
    let durable_log = TxDurableLog::open_file_backed_with_allocator_lock(
        &first_log,
        shared.durable_log_allocator_lock(),
    )
    .unwrap();
    runtime
        .defer_linear_undo_cleanup(
            71,
            durable_log.cleanup_identity().clone(),
            [persist::LinearUndoChunkId {
                chunk_start_block: 7,
                generation: 1,
                durable_region_index: 0,
            }]
            .into_iter()
            .collect(),
        )
        .unwrap();

    let error = runtime
        .record_created_file_backed_storage(&second_tmemory, &second_log, 64)
        .unwrap_err();
    assert!(error.to_string().contains(
        "cannot replace shared durable storage while cleanup for another backend is pending"
    ));
    assert_eq!(
        runtime
            .shared_file_backed_storage()
            .unwrap()
            .unwrap()
            .tx_log_path(),
        first_log
    );
}

#[test]
fn pending_cleanup_rejects_durable_log_creation_before_touching_target() {
    let dir = tempfile::tempdir().unwrap();
    let first_log = dir.path().join("first-log.bin");
    let replacement_log = dir.path().join("replacement-log.bin");
    let durable_log = TxDurableLog::create_file_backed(&first_log, 64).unwrap();
    let runtime = TransactionRegionRuntime::new_for_test();
    runtime
        .defer_linear_undo_cleanup(
            72,
            durable_log.cleanup_identity().clone(),
            [persist::LinearUndoChunkId {
                chunk_start_block: 8,
                generation: 1,
                durable_region_index: 0,
            }]
            .into_iter()
            .collect(),
        )
        .unwrap();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(72));
    state.set_shared_region_runtime(Some(runtime));

    let error = state
        .create_file_backed_durable_log(&replacement_log, 64)
        .unwrap_err();
    assert!(error.to_string().contains(
        "cannot replace shared durable storage while cleanup for another backend is pending"
    ));
    assert!(!replacement_log.exists());
}

#[test]
fn storage_creation_transition_serializes_concurrent_cleanup_handoff() {
    let runtime = TransactionRegionRuntime::new_for_test();
    let (durable_log, _) = TxDurableLog::recording_backend_for_test();
    let durable_log_identity = durable_log.cleanup_identity().clone();
    let creator_runtime = runtime.clone();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let creator = std::thread::spawn(move || {
        creator_runtime
            .with_no_deferred_cleanup_during_storage_creation(|| {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok(())
            })
            .unwrap();
    });
    entered_rx.recv().unwrap();

    let cleanup_runtime = runtime.clone();
    let (cleanup_started_tx, cleanup_started_rx) = std::sync::mpsc::channel();
    let (cleanup_finished_tx, cleanup_finished_rx) = std::sync::mpsc::channel();
    let cleanup = std::thread::spawn(move || {
        cleanup_started_tx.send(()).unwrap();
        cleanup_runtime
            .defer_linear_undo_cleanup(
                73,
                durable_log_identity,
                [persist::LinearUndoChunkId {
                    chunk_start_block: 9,
                    generation: 1,
                    durable_region_index: 0,
                }]
                .into_iter()
                .collect(),
            )
            .unwrap();
        cleanup_finished_tx.send(()).unwrap();
    });
    cleanup_started_rx.recv().unwrap();
    assert!(
        cleanup_finished_rx
            .recv_timeout(std::time::Duration::from_millis(50))
            .is_err()
    );

    release_tx.send(()).unwrap();
    creator.join().unwrap();
    cleanup_finished_rx
        .recv_timeout(super::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT)
        .unwrap();
    cleanup.join().unwrap();
}

#[test]
fn active_commit_rejects_storage_transition_without_changing_runtime_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let first_tmemory = dir.path().join("first-tmemory.bin");
    let first_log = dir.path().join("first-log.bin");
    let replacement_tmemory = dir.path().join("replacement-tmemory.bin");
    let replacement_log = dir.path().join("replacement-log.bin");
    let runtime =
        TransactionRegionRuntime::create_file_backed_for_test(&first_tmemory, &first_log, 64)
            .unwrap();
    let _active_commit = runtime.begin_user_transaction_region_for_test().unwrap();

    let error = runtime
        .transition_to_created_file_backed_storage(
            &replacement_tmemory,
            &replacement_log,
            64,
            |_| -> Result<()> { panic!("transition callback must not run") },
        )
        .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("user transaction commit is active")
    );
    assert_eq!(
        runtime
            .shared_file_backed_storage()
            .unwrap()
            .unwrap()
            .tx_log_path(),
        first_log
    );
    assert!(!replacement_log.exists());
}

#[test]
fn shared_gc_barrier_reclaims_deferred_undo_after_originating_state_is_dropped() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let (origin_log, _) = TxDurableLog::recording_backend_with_retire_failures_for_test(3);
    let mut origin =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(26), origin_log);
    origin.set_shared_region_runtime(Some(runtime.clone()));
    let (stream_id, _) = origin.durable_publication_ids().unwrap();
    let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0035, 7, vec![2, 4, 6, 8]);
    let (publication_stream, publication_txid) = origin.prepare_publication_for_test().unwrap();
    let marker = origin
        .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
        .unwrap();
    let (publication_stream, publication_txid) = origin.prepare_publication_for_test().unwrap();
    origin
        .publish_commit_lp(publication_stream, publication_txid, marker)
        .unwrap();
    origin.complete_commit().unwrap();
    let origin_log_identity = origin.durable_log.cleanup_identity().clone();
    assert!(
        runtime
            .deferred_linear_undo_cleanup_for_stream(stream_id, &origin_log_identity)
            .unwrap()
            .is_some()
    );
    drop(origin);

    let (cleanup_log, cleanup_events) = TxDurableLog::recording_backend_for_test();
    let mut cleanup =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(27), cleanup_log);
    cleanup.complete_commit().unwrap();
    cleanup.set_shared_region_runtime(Some(runtime.clone()));
    let mut objects = ObjectTable::default();
    cleanup
        .persistent_mark_sweep_collect_for_test(&mut objects)
        .unwrap();

    assert!(
        runtime
            .deferred_linear_undo_cleanup_for_stream(stream_id, &origin_log_identity)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        count_retire_committed_linear_undo_attempts(
            &cleanup_events.lock().unwrap(),
            marker.chunk_start_block,
        ),
        0
    );

    cleanup
        .durable_log
        .set_cleanup_identity_for_test(origin_log_identity.clone());
    cleanup
        .persistent_mark_sweep_collect_for_test(&mut objects)
        .unwrap();

    assert!(
        runtime
            .deferred_linear_undo_cleanup_for_stream(stream_id, &origin_log_identity)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        count_retire_committed_linear_undo_attempts(
            &cleanup_events.lock().unwrap(),
            marker.chunk_start_block,
        ),
        1
    );
    let reclaimed = runtime
        .current_thread_log_segment_for_test()
        .unwrap()
        .stream_id();
    runtime
        .release_current_thread_log_segment_for_test()
        .unwrap();
    assert!(reclaimed > stream_id);
}

#[test]
fn deferred_undo_retirement_does_not_retry_successful_chunks() {
    let (durable_log, events) = TxDurableLog::recording_backend_with_retire_failures_for_test(1);
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(24), durable_log);
    let first = persist::LinearUndoChunkId {
        chunk_start_block: 10,
        generation: 1,
        durable_region_index: 0,
    };
    let second = persist::LinearUndoChunkId {
        chunk_start_block: 20,
        generation: 1,
        durable_region_index: 0,
    };
    state
        .post_commit_linear_undo_chunks
        .insert(24, [first, second].into_iter().collect());

    state.retry_post_commit_linear_undo_retirement_for_stream(24);
    assert_eq!(
        state
            .post_commit_linear_undo_chunks
            .get(&24)
            .unwrap()
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![first]
    );
    assert_eq!(
        count_retire_committed_linear_undo_attempts(&events.lock().unwrap(), 20),
        1
    );

    state.retry_post_commit_linear_undo_retirement_for_stream(24);
    assert!(!state.post_commit_linear_undo_chunks.contains_key(&24));
    assert_eq!(
        count_retire_committed_linear_undo_attempts(&events.lock().unwrap(), 20),
        1
    );
}

#[test]
fn persistent_gc_barrier_retries_deferred_undo_retirement() {
    let (durable_log, events) = TxDurableLog::recording_backend_for_test();
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(25), durable_log);
    state.complete_commit().unwrap();
    let chunk = persist::LinearUndoChunkId {
        chunk_start_block: 30,
        generation: 2,
        durable_region_index: 0,
    };
    state
        .post_commit_linear_undo_chunks
        .insert(25, [chunk].into_iter().collect());
    let mut objects = ObjectTable::default();

    state
        .persistent_mark_sweep_collect_for_test(&mut objects)
        .unwrap();

    assert!(!state.post_commit_linear_undo_chunks.contains_key(&25));
    assert_eq!(
        count_retire_committed_linear_undo_attempts(&events.lock().unwrap(), 30),
        1
    );
}

#[test]
fn post_commit_linear_undo_cleanup_retries_on_abort_and_drains_queue() {
    let (durable_log, events) = TxDurableLog::recording_backend_with_retire_failures_for_test(3);
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(19), durable_log);
    let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0031, 3, vec![4, 5, 6, 7]);

    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    let marker = state
        .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
        .unwrap();
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    state
        .publish_commit_lp(publication_stream, publication_txid, marker)
        .unwrap();
    state.complete_commit().unwrap();

    assert_eq!(
        post_commit_linear_undo_chunks_for_test(&state, publication_stream).unwrap(),
        vec![persist::LinearUndoChunkId::from_marker(marker)]
    );

    state.begin().unwrap();
    assert_eq!(
        post_commit_linear_undo_chunks_for_test(&state, publication_stream).unwrap(),
        vec![persist::LinearUndoChunkId::from_marker(marker)]
    );
    state.abort().unwrap();

    assert!(
        post_commit_linear_undo_chunks_for_test(&state, publication_stream)
            .unwrap()
            .is_empty()
    );
    let events = events.lock().unwrap();
    let total_attempts =
        count_retire_committed_linear_undo_attempts(&events, marker.chunk_start_block);
    let failed_attempts =
        count_retire_committed_linear_undo_failures(&events, marker.chunk_start_block);
    assert_eq!(failed_attempts, 3);
    assert_eq!(total_attempts, 4);
}

#[test]
fn post_commit_linear_undo_cleanup_retries_on_abort_allocated_objects_and_drains_queue() {
    let (durable_log, events) = TxDurableLog::recording_backend_with_retire_failures_for_test(3);
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(20), durable_log);
    let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0032, 4, vec![7, 8, 9, 10]);

    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    let marker = state
        .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
        .unwrap();
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    state
        .publish_commit_lp(publication_stream, publication_txid, marker)
        .unwrap();
    state.complete_commit().unwrap();

    assert_eq!(
        post_commit_linear_undo_chunks_for_test(&state, publication_stream).unwrap(),
        vec![persist::LinearUndoChunkId::from_marker(marker)]
    );

    let mut objects = ObjectTable::default();
    state.begin().unwrap();
    let object = objects.allocate_struct(vec![ObjectValue::I32(1)]).unwrap();
    state.record_allocated_object(object).unwrap();
    assert_eq!(
        post_commit_linear_undo_chunks_for_test(&state, publication_stream).unwrap(),
        vec![persist::LinearUndoChunkId::from_marker(marker)]
    );
    state.abort_allocated_objects(&mut objects).unwrap();

    assert!(
        post_commit_linear_undo_chunks_for_test(&state, publication_stream)
            .unwrap()
            .is_empty()
    );
    let events = events.lock().unwrap();
    let total_attempts =
        count_retire_committed_linear_undo_attempts(&events, marker.chunk_start_block);
    let failed_attempts =
        count_retire_committed_linear_undo_failures(&events, marker.chunk_start_block);
    assert_eq!(failed_attempts, 3);
    assert_eq!(total_attempts, 4);
}

#[test]
fn post_commit_linear_undo_cleanup_retries_on_suspended_abort_and_drains_queue() {
    let (durable_log, events) = TxDurableLog::recording_backend_with_retire_failures_for_test(4);
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(21), durable_log);
    let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0033, 5, vec![11, 12, 13, 14]);

    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    let marker = state
        .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
        .unwrap();
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    state
        .publish_commit_lp(publication_stream, publication_txid, marker)
        .unwrap();
    state.complete_commit().unwrap();

    let suspended = TransactionId::from_raw(121);
    assert_eq!(state.enter_transaction(suspended).unwrap(), None);
    state.restore_transaction(None).unwrap();
    assert!(state.transaction_is_open(suspended));
    assert_eq!(
        post_commit_linear_undo_chunks_for_test(&state, publication_stream).unwrap(),
        vec![persist::LinearUndoChunkId::from_marker(marker)]
    );
    assert!(state.abort_transaction(suspended).unwrap());

    assert!(
        post_commit_linear_undo_chunks_for_test(&state, publication_stream)
            .unwrap()
            .is_empty()
    );
    let events = events.lock().unwrap();
    let total_attempts =
        count_retire_committed_linear_undo_attempts(&events, marker.chunk_start_block);
    let failed_attempts =
        count_retire_committed_linear_undo_failures(&events, marker.chunk_start_block);
    assert_eq!(failed_attempts, 4);
    assert_eq!(total_attempts, 5);
}

#[test]
fn post_commit_linear_undo_cleanup_retries_on_suspended_abort_allocated_objects_and_drains_queue() {
    let (durable_log, events) = TxDurableLog::recording_backend_with_retire_failures_for_test(4);
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(22), durable_log);
    let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0034, 6, vec![15, 16, 17, 18]);

    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    let marker = state
        .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
        .unwrap();
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    state
        .publish_commit_lp(publication_stream, publication_txid, marker)
        .unwrap();
    state.complete_commit().unwrap();

    let suspended = TransactionId::from_raw(122);
    let mut objects = ObjectTable::default();
    assert_eq!(state.enter_transaction(suspended).unwrap(), None);
    let object = objects.allocate_struct(vec![ObjectValue::I32(1)]).unwrap();
    state.record_allocated_object(object).unwrap();
    state.restore_transaction(None).unwrap();
    assert!(state.transaction_is_open(suspended));
    assert_eq!(
        post_commit_linear_undo_chunks_for_test(&state, publication_stream).unwrap(),
        vec![persist::LinearUndoChunkId::from_marker(marker)]
    );
    assert!(
        state
            .abort_transaction_allocated_objects(&mut objects, suspended)
            .unwrap()
    );

    assert!(
        post_commit_linear_undo_chunks_for_test(&state, publication_stream)
            .unwrap()
            .is_empty()
    );
    let events = events.lock().unwrap();
    let total_attempts =
        count_retire_committed_linear_undo_attempts(&events, marker.chunk_start_block);
    let failed_attempts =
        count_retire_committed_linear_undo_failures(&events, marker.chunk_start_block);
    assert_eq!(failed_attempts, 4);
    assert_eq!(total_attempts, 5);
}

#[test]
fn transaction_state_rejects_unknown_object_publication_layout_before_log_write() {
    let (durable_log, events) = TxDurableLog::recording_backend_for_test();
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(18), durable_log);
    let objects = ObjectTable::default();
    let publication = persist::PendingPublication::persistent_object(
        crate::runtime::vm::PackedGranuleDomain::TStruct,
        41,
        7,
        999,
        encode_object_record_for_test(
            41,
            7,
            999,
            &ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        )
        .unwrap(),
    )
    .unwrap();

    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    let err = state
        .publish_object_publications_before_commit(
            publication_stream,
            publication_txid,
            &objects,
            &[publication],
        )
        .unwrap_err()
        .to_string();

    assert!(err.contains("unknown persistent type layout id: 999"));
    assert!(state.durable_log_entries_for_test(18).is_empty());
    let events = events.lock().unwrap();
    assert!(!events.iter().any(|event| {
        matches!(
            event,
            persist::RecordingBackendEvent::AppendDataRecord(
                persist::DurableDataStream::ObjectPublication
            )
        )
    }));
    assert!(!events.iter().any(|event| {
        matches!(
            event,
            persist::RecordingBackendEvent::AppendLogEntry(
                crate::runtime::vm::TxLogEntryRole::TObjectPub
            )
        )
    }));
}

#[test]
fn transaction_state_persists_type_layout_before_object_publication_writes() {
    let (durable_log, events) = TxDurableLog::recording_backend_for_test();
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(19), durable_log);
    let mut objects = ObjectTable::default();
    let layout = type_layout::PersistentTypeLayout::Struct {
        id: type_layout::TypeLayoutId::new(101).unwrap(),
        fingerprint: 0x0101_0000_0000_0001,
        body_size: 16,
        fields: vec![type_layout::StructTraceField {
            field_index: 0,
            field_offset: 0,
            value_size: 8,
            kind: type_layout::TraceSlotKind::Scalar,
        }],
    };
    objects.register_type_layout(layout.clone()).unwrap();
    let publication = persist::PendingPublication::persistent_object(
        crate::runtime::vm::PackedGranuleDomain::TStruct,
        41,
        7,
        layout.id().get(),
        encode_object_record_for_test(
            41,
            7,
            layout.id().get(),
            &ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        )
        .unwrap(),
    )
    .unwrap();

    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    let marker = state
        .publish_object_publications_before_commit(
            publication_stream,
            publication_txid,
            &objects,
            &[publication],
        )
        .unwrap()
        .unwrap();
    assert_eq!(marker.role, crate::runtime::vm::TxLogEntryRole::TObjectPub);

    let events = events.lock().unwrap().clone();
    let ensure_index = events
        .iter()
        .position(|event| {
            matches!(
                event,
                persist::RecordingBackendEvent::EnsureTypeLayout(id) if *id == layout.id().get()
            )
        })
        .unwrap();
    let data_index = events
        .iter()
        .position(|event| {
            matches!(
                event,
                persist::RecordingBackendEvent::AppendDataRecord(
                    persist::DurableDataStream::ObjectPublication
                )
            )
        })
        .unwrap();
    let log_index = events
        .iter()
        .position(|event| {
            matches!(
                event,
                persist::RecordingBackendEvent::AppendLogEntry(
                    crate::runtime::vm::TxLogEntryRole::TObjectPub
                )
            )
        })
        .unwrap();

    assert!(ensure_index < data_index);
    assert!(ensure_index < log_index);
}

#[test]
fn transaction_state_does_not_publish_volatile_object_payload_to_durable_log() {
    let mut objects = ObjectTable::default();
    let object = objects.allocate_struct(vec![ObjectValue::I32(1)]).unwrap();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(9))
        .unwrap();
    let mut publications = Vec::new();
    assert!(
        state
            .commit_object_payloads_into(&mut objects, &mut publications)
            .unwrap()
    );

    assert!(publications.is_empty());
}

#[test]
fn file_backed_mixed_commit_recovers_tmemory_and_reuses_committed_linear_undo_chunk() {
    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let mut tmemory = crate::runtime::vm::TMemory::new(
        TransactionConfig::with_file_backed_tmemory_path(tmemory_path.clone()).unwrap(),
        1,
        Some(1),
    )
    .unwrap();
    let old_granule = vec![0x11; TMEMORY_GRANULE_SIZE];
    let new_granule = vec![0x22; TMEMORY_GRANULE_SIZE];
    tmemory
        .commit_staged_tmemory_granule(0, &old_granule)
        .unwrap();

    let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64).unwrap();
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(31), durable_log);
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x101, vec![ObjectValue::I32(1)])
        .unwrap();

    let undo = tmemory
        .prepare_tmemory_undo_record(Some(7), 0, 0, &new_granule)
        .unwrap();
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    let tmemory_marker = state
        .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
        .unwrap();
    tmemory
        .commit_staged_tmemory_granule(0, &new_granule)
        .unwrap();

    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(9))
        .unwrap();
    state.stage_global(0, GlobalSnapshot::GcRef(0x101)).unwrap();
    commit_active_file_backed_publications_for_test(31, &mut objects, &mut state).unwrap();
    // The commit's stream holds its undo chunk until the stream ends: the
    // state's drop (its durable log's) ends it.
    drop(state);
    clear_current_thread_transaction_for_test();

    let recovered = TxDurableLog::recover_file_backed_for_test(&tx_log_path).unwrap();
    assert!(recovered.tmemory_undo_rollbacks.is_empty());
    tmemory
        .apply_file_backed_recovered_tmemory_undo_rollbacks_for_test(
            recovered.tmemory_undo_rollbacks,
        )
        .unwrap();
    assert_eq!(
        tmemory.read_committed(0..TMEMORY_GRANULE_SIZE).unwrap(),
        new_granule
    );
    let tmemory_file = std::fs::read(&tmemory_path).unwrap();
    assert_eq!(
        &tmemory_file[..TMEMORY_GRANULE_SIZE],
        new_granule.as_slice()
    );

    let recovered_region =
        crate::runtime::vm::block_region::reopen_and_recover_file_backed_region_for_test(
            &tx_log_path,
        )
        .unwrap();
    let object_winners = recovered_region.committed_object_winners().unwrap();
    let mut recovered_objects = ObjectTable::default();
    recovered_objects
        .rebuild_from_recovery_with_source_for_test(
            &recovered_region.type_layouts,
            &object_winners,
            recovered_mapped_source_for_test(&recovered_region),
        )
        .unwrap();
    assert_eq!(
        recovered_objects.payload(object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(9)])
    );

    let mut region =
        crate::runtime::vm::block_region::FileBackedMemoryBlockRegion::open_for_test(&tx_log_path)
            .unwrap();
    let stream = region.alloc_stream(32).unwrap();
    let record = crate::runtime::vm::TMemory::encode_granule_undo_data_record(
        0x1000_0000_0000_0008,
        1,
        crate::runtime::vm::PackedGranuleDomain::TMemory as u16,
        0,
        &[0x33; 16],
    )
    .unwrap();
    let location = region.append_data_record(stream, &record).unwrap();

    assert_eq!(location.chunk_start_block, tmemory_marker.chunk_start_block);
    assert_eq!(
        region.block_generation(location.data_block).unwrap(),
        tmemory_marker.data_block_generation + 1
    );
}

#[test]
fn file_backed_mixed_loose_end_rolls_back_tmemory_and_drops_object_publication() {
    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let mut tmemory = crate::runtime::vm::TMemory::new(
        TransactionConfig::with_file_backed_tmemory_path(tmemory_path.clone()).unwrap(),
        1,
        Some(1),
    )
    .unwrap();
    let old_granule = vec![0x33; TMEMORY_GRANULE_SIZE];
    let new_granule = vec![0x44; TMEMORY_GRANULE_SIZE];
    tmemory
        .commit_staged_tmemory_granule(0, &old_granule)
        .unwrap();

    let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64).unwrap();
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(32), durable_log);
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x102, vec![ObjectValue::I32(1)])
        .unwrap();

    let undo = tmemory
        .prepare_tmemory_undo_record(Some(7), 0, 0, &new_granule)
        .unwrap();
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    state
        .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
        .unwrap();
    tmemory
        .commit_staged_tmemory_granule(0, &new_granule)
        .unwrap();

    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(9))
        .unwrap();
    let mut publications = Vec::new();
    assert!(
        state
            .commit_object_payloads_into(&mut objects, &mut publications)
            .unwrap()
    );
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    state
        .publish_object_publications_before_commit(
            publication_stream,
            publication_txid,
            &objects,
            &publications,
        )
        .unwrap();
    drop(state);
    clear_current_thread_transaction_for_test();

    let recovered = TxDurableLog::recover_file_backed_for_test(&tx_log_path).unwrap();
    assert_eq!(recovered.tmemory_undo_rollbacks.len(), 1);
    assert!(recovered.object_winners.is_empty());
    tmemory
        .apply_file_backed_recovered_tmemory_undo_rollbacks_for_test(
            recovered.tmemory_undo_rollbacks,
        )
        .unwrap();
    assert_eq!(
        tmemory.read_committed(0..TMEMORY_GRANULE_SIZE).unwrap(),
        old_granule
    );
    let tmemory_file = std::fs::read(&tmemory_path).unwrap();
    assert_eq!(
        &tmemory_file[..TMEMORY_GRANULE_SIZE],
        old_granule.as_slice()
    );

    let object_winners =
        crate::runtime::vm::block_region::reopen_and_recover_file_backed_object_winners_for_test(
            &tx_log_path,
        )
        .unwrap();
    assert!(object_winners.is_empty());
}

mod file_backed_object_layout_recovery {
    use super::*;

    fn synthetic_directory_location_for_test(
        data_record_offset: usize,
        record_len: u64,
    ) -> PersistentObjectRecordLocation {
        let block_size = crate::runtime::vm::block_region::BLOCK_SIZE;
        PersistentObjectRecordLocation {
            data_block: u32::try_from(data_record_offset / block_size).unwrap(),
            data_offset: u32::try_from(data_record_offset % block_size).unwrap(),
            data_record_offset: u64::try_from(data_record_offset).unwrap(),
            record_len,
        }
    }

    fn synthetic_directory_entry_for_test(
        object_id: ObjectId,
        directory_version: u64,
        record_version: u32,
        kind: ObjectKind,
        type_layout_id: u32,
        record_bytes: Vec<u8>,
    ) -> (
        crate::runtime::vm::block_region::SyntheticRecoveredWinnerSourceHandle,
        PersistentObjectDirectoryEntry,
    ) {
        let (fixture_source, recovered_source) = synthetic_recovered_mapped_source_for_test();
        let winner = recovered_object_winner_with_location_for_test(
            &fixture_source,
            object_id.object_index,
            record_version,
            kind as u16,
            type_layout_id,
            0,
            0,
            record_bytes,
        );
        let location =
            synthetic_directory_location_for_test(winner.data_record_offset, winner.record_len);
        (
            fixture_source,
            PersistentObjectDirectoryEntry {
                object_id,
                kind,
                directory_version,
                record_version: winner.version,
                type_layout_id: winner.type_layout_id,
                runtime_type_index: None,
                record_source: Some(PersistentObjectRecordSource {
                    mapped_source: recovered_source,
                    location,
                }),
            },
        )
    }

    #[test]
    fn persistent_struct_with_only_scalars_recovers_payload_and_layout() {
        let ((object, layout_id), recovered) =
            inspect_file_backed_object_layout_case_for_test(201, |objects, state| {
                let object = objects
                    .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                        0x901,
                        201,
                        1,
                        vec![ObjectValue::I32(1), ObjectValue::I64(2)],
                    )?;
                let layout_id = objects.live_slot(object)?.type_layout_id;
                state.acquire_object_write(objects, object)?;
                state.stage_struct_field(objects, object, 0, ObjectValue::I32(9))?;
                Ok((object, layout_id))
            })
            .unwrap();

        assert_eq!(recovered.object_winners.len(), 1);
        assert_eq!(recovered.object_winners[0].object_id, object.object_index);
        assert_eq!(recovered.object_winners[0].type_layout_id, layout_id);
        assert_eq!(
            recovered.rebuilt.payload(object).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(9), ObjectValue::I64(2)])
        );
        assert_eq!(
            recovered.rebuilt.live_slot(object).unwrap().type_layout_id,
            layout_id
        );
        assert!(
            recovered
                .recovered_region
                .type_layouts
                .contains(type_layout::TypeLayoutId::new(layout_id).unwrap())
        );
    }

    #[test]
    fn persistent_struct_with_object_reference_recovers_payload_and_identity() {
        let ((owner, target, owner_layout_id), recovered) =
            inspect_file_backed_object_layout_case_for_test(202, |objects, state| {
                let target = objects
                    .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                        0x902,
                        202,
                        2,
                        vec![ObjectValue::I32(1)],
                    )?;
                let owner = objects
                    .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                        0x903,
                        202,
                        3,
                        vec![ObjectValue::I32(4), ObjectValue::Ref(None)],
                    )?;
                let owner_layout_id = objects.live_slot(owner)?.type_layout_id;
                state.acquire_object_write(objects, target)?;
                state.stage_struct_field(objects, target, 0, ObjectValue::I32(7))?;
                state.acquire_object_write(objects, owner)?;
                state.stage_struct_field(objects, owner, 0, ObjectValue::I32(9))?;
                state.stage_struct_field(objects, owner, 1, ObjectValue::Ref(Some(target)))?;
                Ok((owner, target, owner_layout_id))
            })
            .unwrap();

        assert_eq!(
            recovered.rebuilt.payload(target).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(7)])
        );
        assert_eq!(
            recovered.rebuilt.payload(owner).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(9), ObjectValue::Ref(Some(target)),])
        );
        assert_eq!(
            recovered.rebuilt.trace_object_ids(owner).unwrap(),
            vec![target]
        );
        assert_eq!(
            recovered.rebuilt.live_slot(owner).unwrap().type_layout_id,
            owner_layout_id
        );
    }

    #[test]
    fn durable_func_extern_refs_survive_object_payload_recovery() {
        let func = DurableFuncIdentity {
            module_fingerprint: 0x2060_0000_0000_0001,
            function_index: 3,
            type_layout_id: type_layout::TypeLayoutId::BUILTIN_FUNC,
        };
        let extern_ = DurableExternIdentity {
            namespace: 206,
            handle: 0x2060_0000_0000_0002,
            type_layout_id: type_layout::TypeLayoutId::BUILTIN_EXTERN,
        };

        let ((object, layout_id), recovered) =
            inspect_file_backed_object_layout_case_for_test(206, |objects, state| {
                let object = objects
                    .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                        0x920,
                        206,
                        10,
                        vec![ObjectValue::I32(0), ObjectValue::I32(0)],
                    )?;
                let layout_id = objects.live_slot(object)?.type_layout_id;
                state.acquire_object_write(objects, object)?;
                state.stage_struct_field(objects, object, 0, ObjectValue::FuncRef(func))?;
                state.stage_struct_field(objects, object, 1, ObjectValue::ExternRef(extern_))?;
                Ok((object, layout_id))
            })
            .unwrap();

        assert_eq!(recovered.object_winners.len(), 1);
        assert_eq!(recovered.object_winners[0].object_id, object.object_index);
        assert_eq!(recovered.object_winners[0].type_layout_id, layout_id);
        assert_eq!(
            recovered.rebuilt.payload(object).unwrap(),
            ObjectPayload::Struct(vec![
                ObjectValue::FuncRef(func),
                ObjectValue::ExternRef(extern_),
            ])
        );
        assert_eq!(
            recovered.rebuilt.trace_object_ids(object).unwrap(),
            Vec::new()
        );
        assert_eq!(recovered.rebuilt.live_count(), 1);
    }

    #[test]
    fn persistent_array_of_scalars_recovers_payload_and_layout() {
        let ((object, layout_id), recovered) =
            inspect_file_backed_object_layout_case_for_test(203, |objects, state| {
                let object = objects
                    .allocate_persistent_array_for_gc_ref_with_wasmtime_fixed_type_namespace(
                        0x904,
                        203,
                        4,
                        4,
                        false,
                        vec![
                            ObjectValue::I32(1),
                            ObjectValue::I32(2),
                            ObjectValue::I32(3),
                        ],
                    )?;
                let layout_id = objects.live_slot(object)?.type_layout_id;
                state.acquire_object_write(objects, object)?;
                state.stage_array_element(objects, object, 1, ObjectValue::I32(9))?;
                Ok((object, layout_id))
            })
            .unwrap();

        assert_eq!(recovered.object_winners.len(), 1);
        assert_eq!(recovered.object_winners[0].object_id, object.object_index);
        assert_eq!(recovered.object_winners[0].type_layout_id, layout_id);
        assert_eq!(
            recovered.rebuilt.payload(object).unwrap(),
            ObjectPayload::Array(vec![
                ObjectValue::I32(1),
                ObjectValue::I32(9),
                ObjectValue::I32(3),
            ])
        );
        assert_eq!(
            recovered.rebuilt.live_slot(object).unwrap().type_layout_id,
            layout_id
        );
    }

    #[test]
    fn persistent_array_of_object_references_recovers_payload_and_identity() {
        let ((array, first, second, layout_id), recovered) =
            inspect_file_backed_object_layout_case_for_test(204, |objects, state| {
                let first = objects
                    .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                        0x905,
                        204,
                        5,
                        vec![ObjectValue::I32(1)],
                    )?;
                let second = objects
                    .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                        0x906,
                        204,
                        6,
                        vec![ObjectValue::I32(2)],
                    )?;
                let array = objects
                    .allocate_persistent_array_for_gc_ref_with_wasmtime_fixed_type_namespace(
                        0x907,
                        204,
                        7,
                        PERSISTENT_OBJECT_ABI_SLOT_SIZE,
                        true,
                        vec![ObjectValue::Ref(None), ObjectValue::Ref(Some(first))],
                    )?;
                let layout_id = objects.live_slot(array)?.type_layout_id;
                state.acquire_object_write(objects, first)?;
                state.stage_struct_field(objects, first, 0, ObjectValue::I32(11))?;
                state.acquire_object_write(objects, second)?;
                state.stage_struct_field(objects, second, 0, ObjectValue::I32(22))?;
                state.acquire_object_write(objects, array)?;
                state.stage_array_element(objects, array, 0, ObjectValue::Ref(Some(second)))?;
                Ok((array, first, second, layout_id))
            })
            .unwrap();

        assert_eq!(
            recovered.rebuilt.payload(array).unwrap(),
            ObjectPayload::Array(vec![
                ObjectValue::Ref(Some(second)),
                ObjectValue::Ref(Some(first)),
            ])
        );
        assert_eq!(
            recovered.rebuilt.trace_object_ids(array).unwrap(),
            vec![second, first]
        );
        assert_eq!(
            recovered.rebuilt.live_slot(array).unwrap().type_layout_id,
            layout_id
        );
    }

    #[test]
    fn missing_layout_metadata_rejects_recovery() {
        let publication = encoded_object_publication_for_recovery_test(
            41,
            2,
            701,
            ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        );

        let recovered =
            recover_file_backed_object_without_layout_metadata_for_test(&publication).unwrap();
        assert_eq!(recovered.root_object_ids, vec![41]);
        assert_eq!(recovered.type_layouts.iter().count(), 0);
        let err = recovered.materialize_reachable_objects().unwrap_err();

        assert!(
            err.to_string()
                .contains("unknown persistent type layout id: 701"),
            "{err:?}"
        );
    }

    #[test]
    fn volatile_object_table_metadata_is_rebuilt_by_object_id_after_recovery() {
        let ((target, owner), recovered) =
            inspect_file_backed_object_layout_case_for_test(205, |objects, state| {
                let target = objects
                    .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                        0x908,
                        205,
                        8,
                        vec![ObjectValue::I32(5)],
                    )?;
                let owner = objects
                    .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                        0x909,
                        205,
                        9,
                        vec![ObjectValue::I32(6), ObjectValue::Ref(None)],
                    )?;
                state.acquire_object_write(objects, target)?;
                state.stage_struct_field(objects, target, 0, ObjectValue::I32(15))?;
                state.acquire_object_write(objects, owner)?;
                state.stage_struct_field(objects, owner, 0, ObjectValue::I32(16))?;
                state.stage_struct_field(objects, owner, 1, ObjectValue::Ref(Some(target)))?;
                Ok((target, owner))
            })
            .unwrap();

        assert!(recovered.rebuilt.live_bridge_gc_refs_to_objects.is_empty());
        assert!(recovered.rebuilt.object_to_live_bridge_gc_ref.is_empty());
        assert_eq!(recovered.rebuilt.live_count(), 2);
        assert_eq!(
            recovered.rebuilt.payload(target).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(15)])
        );
        assert_eq!(
            recovered.rebuilt.payload(owner).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(16), ObjectValue::Ref(Some(target)),])
        );
        assert_eq!(
            recovered.rebuilt.trace_object_ids(owner).unwrap(),
            vec![target]
        );
    }

    #[test]
    fn persistent_gc_file_backed_recovery_rebuilds_only_reachable_object_table() {
        let dir = tempfile::tempdir().unwrap();
        let tx_log_path = dir.path().join("persistent-gc-recovery.bin");
        let root = ObjectId { object_index: 41 };
        let garbage = ObjectId { object_index: 42 };

        crate::runtime::vm::block_region::create_file_backed_region_image(&tx_log_path, 128)
            .unwrap();
        crate::runtime::vm::block_region::publish_committed_struct_object(
            &tx_log_path,
            1,
            root.object_index,
            1,
            12,
            &[1, 2],
        )
        .unwrap();
        crate::runtime::vm::block_region::publish_committed_struct_object(
            &tx_log_path,
            2,
            garbage.object_index,
            1,
            12,
            &[9, 8],
        )
        .unwrap();
        crate::runtime::vm::block_region::publish_committed_global_object_root(
            &tx_log_path,
            3,
            root.object_index,
        )
        .unwrap();

        let (recovered_region, object_winners) =
            inspect_file_backed_object_publications_for_test(&tx_log_path).unwrap();
        let mut rebuilt = ObjectTable::default();
        let report = rebuilt
            .rebuild_reachable_from_recovery_with_source_for_test(
                &recovered_region.type_layouts,
                &object_winners,
                &recovered_region.root_object_ids,
                recovered_mapped_source_for_test(&recovered_region),
            )
            .unwrap();

        let reachable = recovered_region.materialize_reachable_objects().unwrap();
        assert_eq!(
            reachable
                .iter()
                .map(|w| ObjectId {
                    object_index: w.object_id
                })
                .collect::<BTreeSet<_>>(),
            report.mark.reachable
        );
        assert_eq!(recovered_region.root_object_ids, vec![root.object_index]);
        assert_eq!(report.installed_winners, vec![root.object_index]);
        assert!(
            report
                .skipped_unreachable_winners
                .contains(&garbage.object_index)
        );
        assert_eq!(
            rebuilt.payload(root).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(1), ObjectValue::I32(2)])
        );
        assert!(rebuilt.payload(garbage).is_err());
        assert_eq!(rebuilt.live_count(), 1);
    }

    #[test]
    fn recovered_object_table_installs_mapped_records_without_copying_record_bytes() -> Result<()> {
        let temp = tempfile::Builder::new()
            .prefix("wasmtime-mapped-object-table")
            .tempdir()?;
        let path = temp.path().join("region.bin");
        let mut region =
            crate::runtime::vm::block_region::FileBackedMemoryBlockRegion::create_for_test(
                &path, 8,
            )?;
        crate::runtime::vm::block_region::publish_committed_struct_object(
            &path,
            7,
            41,
            1,
            type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
            &[7],
        )?;
        crate::runtime::vm::block_region::publish_committed_global_object_root(&path, 8, 41)?;
        region.refresh_from_image()?;

        let recovered =
            crate::runtime::vm::block_region::reopen_and_recover_file_backed_region_for_runtime(
                &path,
            )?;
        let winners = recovered.committed_object_winners()?;
        let source = region
            .view()
            .mapped_region_source()
            .context("file-backed test region must expose mapped source")?;
        let mut objects = ObjectTable::default();

        object_heap::reset_decode_record_calls_for_test();
        objects.rebuild_from_mapped_recovered_object_winners(
            &recovered.type_layouts,
            &winners,
            source,
        )?;

        assert_eq!(
            object_heap::decode_record_calls_for_test(),
            0,
            "mapped recovery rebuild must not materialize recovered object payloads through decode_record"
        );
        assert_eq!(
            objects.payload(ObjectId { object_index: 41 })?,
            ObjectPayload::Struct(vec![ObjectValue::I32(7)])
        );
        assert!(
            objects.current_record_is_persistent_mapped_for_test(ObjectId { object_index: 41 })?
        );
        Ok(())
    }

    #[test]
    fn store_local_object_table_materializes_shared_persistent_object_entry() -> Result<()> {
        let runtime = TransactionRegionRuntime::new_for_test();
        let temp = tempfile::Builder::new()
            .prefix("wasmtime-shared-object-directory")
            .tempdir()?;
        let path = temp.path().join("region.bin");
        let mut region =
            crate::runtime::vm::block_region::FileBackedMemoryBlockRegion::create_for_test(
                &path, 8,
            )?;
        let object = ObjectId { object_index: 41 };
        crate::runtime::vm::block_region::publish_committed_struct_object(
            &path,
            7,
            object.object_index,
            1,
            type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
            &[7],
        )?;
        crate::runtime::vm::block_region::publish_committed_global_object_root(&path, 8, 41)?;
        region.refresh_from_image()?;

        let recovered =
            crate::runtime::vm::block_region::reopen_and_recover_file_backed_region_for_runtime(
                &path,
            )?;
        let winner = recovered
            .committed_object_winners()?
            .into_iter()
            .find(|winner| winner.object_id == object.object_index)
            .context("expected committed object winner for shared-directory refresh test")?;
        let mapped_source = recovered_mapped_source_for_test(&recovered);
        runtime.install_persistent_object_directory_entries([PersistentObjectDirectoryEntry {
            object_id: object,
            kind: ObjectKind::Struct,
            directory_version: 0,
            record_version: winner.version,
            type_layout_id: winner.type_layout_id,
            runtime_type_index: None,
            record_source: Some(PersistentObjectRecordSource {
                mapped_source,
                location: PersistentObjectRecordLocation {
                    data_block: winner.data_block,
                    data_offset: winner.data_offset,
                    data_record_offset: u64::try_from(winner.data_record_offset).unwrap(),
                    record_len: winner.record_len,
                },
            }),
        }])?;

        let mut objects = ObjectTable::default();
        objects.set_shared_region_runtime(Some(runtime.clone()));

        assert!(objects.live_slot(object).is_err());
        assert!(objects.refresh_persistent_object_from_shared_directory(object)?);
        assert_eq!(objects.live_count(), 1);
        assert!(objects.live_slot(object)?.persistent);
        assert_eq!(
            objects.refreshed_version(object)?,
            runtime.persistent_object_directory_version(object)?
        );
        assert_eq!(
            objects.refreshed_payload(object)?,
            ObjectPayload::Struct(vec![ObjectValue::I32(7)])
        );
        assert!(objects.current_record_is_persistent_mapped_for_test(object)?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn recovered_shared_runtime_advances_persistent_object_id_allocation() -> Result<()> {
        use crate::runtime::vm::TMemory;
        use crate::runtime::vm::block_region::{
            create_file_backed_region_image, publish_committed_struct_object,
        };

        let dir = tempfile::tempdir()?;
        let tmemory_path = dir.path().join("phase.tmemory");
        let tx_log_path = dir.path().join("tx-log.bin");
        let recovered_object = ObjectId { object_index: 41 };

        let tmemory_config =
            TransactionConfig::with_file_backed_tmemory_path(tmemory_path.clone())?;
        drop(TMemory::new(tmemory_config, 1, Some(1))?);
        create_file_backed_region_image(&tx_log_path, 64)?;
        publish_committed_struct_object(
            &tx_log_path,
            1,
            recovered_object.object_index,
            1,
            type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
            &[7],
        )?;

        let runtime =
            crate::runtime::transaction::TransactionRegionRuntime::open_file_backed_for_test(
                &tmemory_path,
                &tx_log_path,
            )?;
        let mut objects = ObjectTable::default();
        objects.set_shared_region_runtime(Some(runtime));

        let new_object =
            objects.allocate_persistent_struct_for_gc_ref(0x7041, vec![ObjectValue::I32(1)])?;
        assert!(new_object.object_index > recovered_object.object_index);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn recovered_shared_runtime_allows_fresh_store_to_materialize_object_without_recopy()
    -> Result<()> {
        use crate::runtime::vm::TMemory;
        use crate::runtime::vm::block_region::{
            create_file_backed_region_image, publish_committed_global_object_root,
            publish_committed_struct_object,
        };

        let dir = tempfile::tempdir()?;
        let tmemory_path = dir.path().join("phase.tmemory");
        let tx_log_path = dir.path().join("tx-log.bin");
        let object = ObjectId { object_index: 41 };

        let tmemory_config =
            TransactionConfig::with_file_backed_tmemory_path(tmemory_path.clone())?;
        drop(TMemory::new(tmemory_config, 1, Some(1))?);
        create_file_backed_region_image(&tx_log_path, 64)?;
        publish_committed_struct_object(&tx_log_path, 1, object.object_index, 1, 101, &[7, 9])?;
        publish_committed_global_object_root(&tx_log_path, 2, object.object_index)?;

        let engine = crate::Engine::default();
        let mut recovered_store = crate::Store::new(&engine, ());
        recovered_store.transaction_open_file_backed_storage_for_test(tmemory_path, tx_log_path)?;
        let recovered_runtime = recovered_store
            .as_store_opaque()
            .transaction_region_runtime()
            .clone();

        let mut fresh_store = crate::Store::new(&engine, ());
        fresh_store.set_transaction_region_runtime_for_test(recovered_runtime);
        assert_eq!(fresh_store.transaction_object_table().live_count(), 0);

        object_heap::reset_decode_record_calls_for_test();
        assert!(
            fresh_store
                .transaction_object_table_mut()
                .refresh_persistent_object_from_shared_directory(object)?
        );
        assert_eq!(
            object_heap::decode_record_calls_for_test(),
            0,
            "shared-directory refresh should install the recovered mapped record without decode"
        );
        assert_eq!(
            fresh_store.transaction_object_table().payload(object)?,
            ObjectPayload::Struct(vec![ObjectValue::I32(7), ObjectValue::I32(9)])
        );
        assert!(
            fresh_store
                .transaction_object_table()
                .current_record_is_persistent_mapped_for_test(object)?
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn recovered_runtime_shared_directory_filters_unreachable_objects() -> Result<()> {
        use crate::runtime::vm::TMemory;
        use crate::runtime::vm::block_region::{
            create_file_backed_region_image, publish_committed_global_object_root,
            publish_committed_struct_object,
        };

        let dir = tempfile::tempdir()?;
        let tmemory_path = dir.path().join("phase.tmemory");
        let tx_log_path = dir.path().join("tx-log.bin");
        let root = ObjectId { object_index: 41 };
        let garbage = ObjectId { object_index: 42 };

        let tmemory_config =
            TransactionConfig::with_file_backed_tmemory_path(tmemory_path.clone())?;
        drop(TMemory::new(tmemory_config, 1, Some(1))?);
        create_file_backed_region_image(&tx_log_path, 64)?;
        publish_committed_struct_object(&tx_log_path, 1, root.object_index, 1, 101, &[7, 9])?;
        publish_committed_struct_object(&tx_log_path, 2, garbage.object_index, 1, 101, &[1, 3])?;
        publish_committed_global_object_root(&tx_log_path, 3, root.object_index)?;

        let runtime =
            crate::runtime::transaction::TransactionRegionRuntime::open_file_backed_for_test(
                &tmemory_path,
                &tx_log_path,
            )?;
        let mut objects = ObjectTable::default();
        objects.set_shared_region_runtime(Some(runtime));

        assert!(objects.refresh_persistent_object_from_shared_directory(root)?);
        assert_eq!(
            objects.payload(root)?,
            ObjectPayload::Struct(vec![ObjectValue::I32(7), ObjectValue::I32(9)])
        );
        assert!(!objects.refresh_persistent_object_from_shared_directory(garbage)?);
        assert!(objects.payload(garbage).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn shared_directory_refresh_rejects_conflicting_recovered_type_layout() -> Result<()> {
        use crate::runtime::vm::TMemory;
        use crate::runtime::vm::block_region::{
            create_file_backed_region_image, publish_committed_global_object_root,
            publish_committed_struct_object,
        };

        let dir = tempfile::tempdir()?;
        let tmemory_path = dir.path().join("phase.tmemory");
        let tx_log_path = dir.path().join("tx-log.bin");
        let object = ObjectId { object_index: 41 };

        let tmemory_config =
            TransactionConfig::with_file_backed_tmemory_path(tmemory_path.clone())?;
        drop(TMemory::new(tmemory_config, 1, Some(1))?);
        create_file_backed_region_image(&tx_log_path, 64)?;
        publish_committed_struct_object(&tx_log_path, 1, object.object_index, 1, 101, &[7, 9])?;
        publish_committed_global_object_root(&tx_log_path, 2, object.object_index)?;

        let runtime =
            crate::runtime::transaction::TransactionRegionRuntime::open_file_backed_for_test(
                &tmemory_path,
                &tx_log_path,
            )?;
        let mut objects = ObjectTable::default();
        objects.set_shared_region_runtime(Some(runtime));
        objects.register_type_layout(type_layout::PersistentTypeLayout::Struct {
            id: type_layout::TypeLayoutId::new(101).unwrap(),
            fingerprint: 0x5354_5255_4354_0065,
            body_size: 8,
            fields: vec![type_layout::StructTraceField {
                field_index: 0,
                field_offset: 0,
                value_size: 8,
                kind: type_layout::TraceSlotKind::ObjectRef,
            }],
        })?;

        let err = objects
            .refresh_persistent_object_from_shared_directory(object)
            .unwrap_err()
            .to_string();
        assert!(err.contains("conflicting persistent type layout for id 101"));
        assert!(objects.live_slot(object).is_err());
        Ok(())
    }

    #[test]
    fn shared_runtime_refresh_skips_live_volatile_object_id_collision() -> Result<()> {
        let runtime = TransactionRegionRuntime::new_for_test();
        let object = ObjectId { object_index: 0 };
        let (_fixture_source, entry) = synthetic_directory_entry_for_test(
            object,
            2,
            3,
            ObjectKind::Struct,
            type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
            encode_object_record_for_test(
                object.object_index,
                3,
                type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
                &ObjectPayload::Struct(vec![ObjectValue::I32(7)]),
            )?,
        );
        runtime.install_persistent_object_directory_entries([entry])?;

        let mut objects = ObjectTable::default();
        objects.set_shared_region_runtime(Some(runtime.clone()));
        let volatile = objects.allocate_struct(vec![ObjectValue::I32(1)])?;
        assert_eq!(volatile, object);
        assert!(!objects.live_slot(volatile)?.persistent);

        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut state = TransactionState::default();
        state.begin_with_region_runtime(&runtime)?;

        assert_eq!(
            state.read_struct_field(&mut objects, volatile, 0)?,
            ObjectValue::I32(1)
        );
        state.stage_struct_field(&mut objects, volatile, 0, ObjectValue::I32(9))?;
        assert_eq!(
            state.read_struct_field(&mut objects, volatile, 0)?,
            ObjectValue::I32(9)
        );
        assert!(!objects.live_slot(volatile)?.persistent);
        assert_eq!(
            objects.payload(volatile)?,
            ObjectPayload::Struct(vec![ObjectValue::I32(1)])
        );
        state.abort()?;
        Ok(())
    }

    #[test]
    fn store_local_object_table_materialized_directory_entry_advances_local_version_counters()
    -> Result<()> {
        let object = ObjectId { object_index: 41 };
        let (_fixture_source, entry) = synthetic_directory_entry_for_test(
            object,
            50,
            40,
            ObjectKind::Struct,
            type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
            encode_object_record_for_test(
                object.object_index,
                40,
                type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
                &ObjectPayload::Struct(vec![ObjectValue::I32(7)]),
            )?,
        );
        let mut objects = ObjectTable::default();

        objects.install_persistent_object_directory_entry(entry)?;

        let copied = objects.persistent_gc_copy_publication_for_test(object)?;
        assert!(
            copied.version > 40,
            "materialized record versions must keep local record-version allocation monotonic"
        );
        objects.install_persistent_gc_copied_publication_for_test(&copied)?;
        assert!(
            objects.version(object)? > 50,
            "materialized directory versions must keep local object-version allocation monotonic"
        );
        Ok(())
    }

    #[test]
    fn store_local_object_table_rejects_shared_directory_entry_with_mismatched_record_header()
    -> Result<()> {
        let object = ObjectId { object_index: 41 };
        let (_fixture_source, entry) = synthetic_directory_entry_for_test(
            object,
            1,
            1,
            ObjectKind::Struct,
            type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
            encode_object_record_for_test(
                99,
                1,
                type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
                &ObjectPayload::Struct(vec![ObjectValue::I32(7)]),
            )?,
        );
        let mut objects = ObjectTable::default();

        let err = objects
            .install_persistent_object_directory_entry(entry)
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("mapped persistent object record id does not match object identity")
        );
        assert!(objects.live_slot(object).is_err());
        Ok(())
    }

    #[test]
    fn store_local_object_table_rejects_directory_materialization_over_live_volatile_slot()
    -> Result<()> {
        let mut objects = ObjectTable::default();
        let object = objects.allocate_struct(vec![ObjectValue::I32(1)])?;
        let original_handle = objects.current_record_handle_for_test(object)?;
        let transaction_handle = objects.transaction_ref_handle_for_object_id(object)?;
        let (_fixture_source, entry) = synthetic_directory_entry_for_test(
            object,
            2,
            3,
            ObjectKind::Struct,
            type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
            encode_object_record_for_test(
                object.object_index,
                3,
                type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
                &ObjectPayload::Struct(vec![ObjectValue::I32(7)]),
            )?,
        );

        let err = objects
            .install_persistent_object_directory_entry(entry)
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("persistent object directory entry collides with live volatile slot")
        );
        assert!(!objects.live_slot(object)?.persistent);
        assert_eq!(
            objects.current_record_handle_for_test(object)?,
            original_handle
        );
        assert_eq!(
            objects.transaction_ref_handle_for_object_id(object)?,
            transaction_handle
        );
        Ok(())
    }

    #[test]
    fn store_local_object_table_materialized_directory_entry_is_removed_from_free_list()
    -> Result<()> {
        let mut objects = ObjectTable::default();
        let object = objects.allocate_struct(vec![ObjectValue::I32(1)])?;
        assert!(objects.free(object)?);
        assert!(objects.free_list.contains(&object));
        let (_fixture_source, entry) = synthetic_directory_entry_for_test(
            object,
            2,
            3,
            ObjectKind::Struct,
            type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
            encode_object_record_for_test(
                object.object_index,
                3,
                type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
                &ObjectPayload::Struct(vec![ObjectValue::I32(7)]),
            )?,
        );

        objects.install_persistent_object_directory_entry(entry)?;

        assert!(!objects.free_list.contains(&object));
        let next = objects.allocate_struct(vec![ObjectValue::I32(2)])?;
        assert_ne!(next, object);
        assert!(objects.live_slot(object)?.persistent);
        Ok(())
    }

    #[test]
    fn store_local_object_table_rejects_directory_entry_with_mismatched_location_offset()
    -> Result<()> {
        let object = ObjectId { object_index: 41 };
        let (_fixture_source, mut entry) = synthetic_directory_entry_for_test(
            object,
            2,
            3,
            ObjectKind::Struct,
            type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
            encode_object_record_for_test(
                object.object_index,
                3,
                type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
                &ObjectPayload::Struct(vec![ObjectValue::I32(7)]),
            )?,
        );
        entry.record_source.as_mut().unwrap().location.data_offset += 1;
        let mut objects = ObjectTable::default();

        let err = objects
            .install_persistent_object_directory_entry(entry)
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("mapped persistent object location does not match data record offset")
        );
        assert!(objects.live_slot(object).is_err());
        Ok(())
    }

    #[test]
    fn store_local_object_table_rejects_directory_entry_with_wrong_kind_type_layout() -> Result<()>
    {
        let object = ObjectId { object_index: 41 };
        let (_fixture_source, entry) = synthetic_directory_entry_for_test(
            object,
            2,
            3,
            ObjectKind::Struct,
            type_layout::TypeLayoutId::DEFAULT_ARRAY.get(),
            encode_object_record_for_test(
                object.object_index,
                3,
                type_layout::TypeLayoutId::DEFAULT_ARRAY.get(),
                &ObjectPayload::Struct(vec![ObjectValue::I32(7)]),
            )?,
        );
        let mut objects = ObjectTable::default();

        let err = objects
            .install_persistent_object_directory_entry(entry)
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("persistent type layout kind Array does not match object kind Struct")
        );
        assert!(objects.live_slot(object).is_err());
        Ok(())
    }

    #[test]
    fn committed_persistent_object_record_is_backed_by_mapped_storage() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let tx_log_path = dir.path().join("persistent-object-records.bin");
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut state = file_backed_fixture_state_for_test(
            &tx_log_path,
            64,
            TransactionId::from_raw(0xa81),
            None,
        )?;
        let mut objects = ObjectTable::default();
        let object = objects.allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
            0xa810,
            0xa81,
            1,
            vec![ObjectValue::I32(1)],
        )?;

        state.acquire_object_write(&mut objects, object)?;
        state.stage_struct_field(&mut objects, object, 0, ObjectValue::I32(42))?;
        state.stage_global(0, GlobalSnapshot::GcRef(0xa810))?;
        commit_active_file_backed_publications_for_test(0xa81, &mut objects, &mut state)?;

        assert!(
            objects.current_record_is_persistent_mapped_for_test(object)?,
            "committed persistent object records must be backed by the mapped durable object heap"
        );
        assert_eq!(
            objects.payload(object)?,
            ObjectPayload::Struct(vec![ObjectValue::I32(42)])
        );
        Ok(())
    }

    #[test]
    fn staged_persistent_object_publication_does_not_replace_live_mapped_record() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let tx_log_path = dir.path().join("persistent-object-stage.bin");
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut state = file_backed_fixture_state_for_test(
            &tx_log_path,
            64,
            TransactionId::from_raw(0xa82),
            None,
        )?;
        let mut objects = ObjectTable::default();
        let object = objects.allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
            0xa820,
            0xa82,
            1,
            vec![ObjectValue::I32(1)],
        )?;

        state.acquire_object_write(&mut objects, object)?;
        state.stage_struct_field(&mut objects, object, 0, ObjectValue::I32(42))?;
        state.stage_global(0, GlobalSnapshot::GcRef(0xa820))?;
        commit_active_file_backed_publications_for_test(0xa82, &mut objects, &mut state)?;
        assert!(objects.current_record_is_persistent_mapped_for_test(object)?);
        let committed_handle = objects.current_record_handle_for_test(object)?;

        // A state attached to a region begins on the region's coordinator, as
        // every production entry does: under MVCC on offsets the read selects
        // the chain member visible at that snapshot.
        let second_tx = match state.shared_region_runtime.clone() {
            Some(runtime) => state.begin_with_region_runtime(&runtime)?,
            None => state.begin()?,
        };
        state.acquire_object_write(&mut objects, object)?;
        state.stage_struct_field(&mut objects, object, 0, ObjectValue::I32(43))?;
        let mut publications = Vec::new();
        assert!(state.commit_object_payloads_into(&mut objects, &mut publications)?);

        assert_eq!(
            objects.current_record_handle_for_test(object)?,
            committed_handle,
            "pre-LP persistent staging must not move the live object table slot to a transient record"
        );
        assert!(objects.current_record_is_persistent_mapped_for_test(object)?);
        assert_eq!(
            objects.payload(object)?,
            ObjectPayload::Struct(vec![ObjectValue::I32(42)])
        );

        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        assert_eq!(u64::from(publication_txid), second_tx.as_raw());
        let markers = state.publish_object_publications_before_commit_with_markers(
            publication_stream,
            publication_txid,
            &objects,
            &publications,
        )?;
        let marker = markers
            .last()
            .copied()
            .context("expected committed persistent object publication")?;
        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        state.publish_commit_lp(publication_stream, publication_txid, marker)?;
        state.complete_commit()?;
        state.install_committed_mapped_object_publications(
            &mut objects,
            &publications,
            &markers,
        )?;

        assert!(objects.current_record_is_persistent_mapped_for_test(object)?);
        assert_ne!(
            objects.current_record_handle_for_test(object)?,
            committed_handle
        );
        assert_eq!(
            objects.payload(object)?,
            ObjectPayload::Struct(vec![ObjectValue::I32(43)])
        );
        Ok(())
    }

    #[test]
    fn committed_mapped_object_publication_updates_shared_directory() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let tx_log_path = dir.path().join("persistent-object-shared-directory.bin");
        let runtime = TransactionRegionRuntime::new_for_test();
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut state = file_backed_fixture_state_for_test(
            &tx_log_path,
            64,
            TransactionId::from_raw(0xa83),
            Some(runtime.clone()),
        )?;
        let mut objects = ObjectTable::default();
        let object = objects.allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
            0xa830,
            0xa83,
            1,
            vec![ObjectValue::I32(1)],
        )?;

        state.acquire_object_write(&mut objects, object)?;
        state.stage_struct_field(&mut objects, object, 0, ObjectValue::I32(42))?;
        commit_active_file_backed_publications_for_test(0xa83, &mut objects, &mut state)?;

        let entry = runtime
            .persistent_object_directory_entry(object)?
            .context("expected shared directory entry after mapped persistent commit")?;
        assert!(entry.record_source.is_some());
        assert!(
            objects.current_record_is_persistent_mapped_for_test(object)?,
            "shared-directory install must keep the local object record mapped"
        );
        assert_eq!(
            objects.payload(object)?,
            ObjectPayload::Struct(vec![ObjectValue::I32(42)])
        );
        Ok(())
    }

    #[test]
    fn shared_object_publications_reserve_global_record_versions_across_store_caches() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let tx_log_path = dir
            .path()
            .join("persistent-object-global-record-versions.bin");
        let runtime = TransactionRegionRuntime::new_for_test();
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut seed_state = file_backed_fixture_state_for_test(
            &tx_log_path,
            64,
            TransactionId::from_raw(0xa84),
            Some(runtime.clone()),
        )?;
        let mut seed_objects = ObjectTable::default();
        let object = seed_objects
            .allocate_persistent_struct_for_gc_ref(0xa840, vec![ObjectValue::I32(1)])?;

        seed_state.acquire_object_write(&mut seed_objects, object)?;
        seed_state.stage_struct_field(&mut seed_objects, object, 0, ObjectValue::I32(10))?;
        commit_active_file_backed_publications_for_test(0xa84, &mut seed_objects, &mut seed_state)?;

        fn object_publication_version(
            publications: &[persist::PendingPublication],
            object: ObjectId,
        ) -> Result<u32> {
            for publication in publications {
                if publication.persistent_object_type_layout_id()?.is_none() {
                    continue;
                }
                let (_, object_index) =
                    crate::runtime::vm::unpack_object_granule_id(publication.logical_id)?;
                if object_index == object.object_index {
                    return Ok(publication.version);
                }
            }
            bail!("missing persistent object publication for {object:?}")
        }

        let mut first_objects = ObjectTable::default();
        first_objects.set_shared_region_runtime(Some(runtime.clone()));
        assert!(first_objects.refresh_persistent_object_from_shared_directory(object)?);

        let mut second_objects = ObjectTable::default();
        second_objects.set_shared_region_runtime(Some(runtime.clone()));
        assert!(second_objects.refresh_persistent_object_from_shared_directory(object)?);

        let mut first_state = TransactionState::default();
        first_state.begin_with_region_runtime(&runtime)?;
        first_state.staged_objects.insert(
            object,
            StagedObjectRecord::new(ObjectPayload::Struct(vec![ObjectValue::I32(11)])),
        );
        let mut first_publications = Vec::new();
        first_state.commit_object_payloads_into(&mut first_objects, &mut first_publications)?;
        let first_version = object_publication_version(&first_publications, object)?;
        first_state.clear_active()?;

        let mut second_state = TransactionState::default();
        second_state.begin_with_region_runtime(&runtime)?;
        second_state.staged_objects.insert(
            object,
            StagedObjectRecord::new(ObjectPayload::Struct(vec![ObjectValue::I32(12)])),
        );
        let mut second_publications = Vec::new();
        second_state.commit_object_payloads_into(&mut second_objects, &mut second_publications)?;
        let second_version = object_publication_version(&second_publications, object)?;
        second_state.clear_active()?;

        assert!(
            second_version > first_version,
            "shared stores must reserve globally increasing object record versions; first={first_version}, second={second_version}"
        );
        Ok(())
    }

    #[test]
    fn file_backed_persistent_gc_recovery_filters_root_replaced_object() {
        let dir = tempfile::tempdir().unwrap();
        let tx_log_path = dir.path().join("persistent-gc-root-replaced.bin");
        let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64).unwrap();
        let mut state = TransactionState::new_for_test_with_durable_log(
            TransactionId::from_raw(0x812),
            durable_log,
        );
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut objects = ObjectTable::default();
        let object_a = objects
            .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                0x8120,
                812,
                1,
                vec![ObjectValue::I32(1)],
            )
            .unwrap();

        state.acquire_object_write(&mut objects, object_a).unwrap();
        state
            .stage_struct_field(&mut objects, object_a, 0, ObjectValue::I32(11))
            .unwrap();
        state
            .stage_global(0, GlobalSnapshot::GcRef(0x8120))
            .unwrap();
        let initial_txid = u32::try_from(state.active_transaction_required_raw().unwrap()).unwrap();
        commit_active_file_backed_publications_for_test(initial_txid, &mut objects, &mut state)
            .unwrap();

        let second_tx = state.begin().unwrap();
        let object_b = objects
            .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                0x8121,
                813,
                2,
                vec![ObjectValue::I32(2)],
            )
            .unwrap();
        state.acquire_object_write(&mut objects, object_b).unwrap();
        state
            .stage_struct_field(&mut objects, object_b, 0, ObjectValue::I32(22))
            .unwrap();
        state
            .stage_global(0, GlobalSnapshot::GcRef(0x8121))
            .unwrap();
        commit_active_file_backed_publications_for_test(
            u32::try_from(second_tx.as_raw()).unwrap(),
            &mut objects,
            &mut state,
        )
        .unwrap();
        drop(state);

        let (recovered, object_winners) =
            inspect_file_backed_object_publications_for_test(&tx_log_path).unwrap();
        assert_eq!(recovered.root_object_ids, vec![object_b.object_index]);
        assert!(
            object_winners
                .iter()
                .any(|winner| winner.object_id == object_a.object_index)
        );
        assert!(
            object_winners
                .iter()
                .any(|winner| winner.object_id == object_b.object_index)
        );

        let mut rebuilt = ObjectTable::default();
        let report = rebuilt
            .rebuild_reachable_from_recovery_with_source_for_test(
                &recovered.type_layouts,
                &object_winners,
                &recovered.root_object_ids,
                recovered_mapped_source_for_test(&recovered),
            )
            .unwrap();

        let reachable = recovered.materialize_reachable_objects().unwrap();
        assert_eq!(
            reachable
                .iter()
                .map(|w| ObjectId {
                    object_index: w.object_id
                })
                .collect::<BTreeSet<_>>(),
            report.mark.reachable
        );
        assert_eq!(report.mark.reachable, object_set([object_b]));
        assert_eq!(report.mark.unreachable_persistent, object_set([object_a]));
        assert!(rebuilt.payload(object_a).is_err());
        assert!(rebuilt.payload(object_b).is_ok());
    }

    #[test]
    fn file_backed_persistent_gc_retires_whole_dead_object_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let tx_log_path = dir.path().join("persistent-gc-retire-whole-dead.bin");
        #[cfg(feature = "transaction-address-offset")]
        let (object_a, object_b) = {
            // Construct two independent selected physical extents for this
            // storage-retirement test. A normal offset COW commit republishes
            // the complete resident graph and would put A beside B again.
            drop(TxDurableLog::create_file_backed(&tx_log_path, 64).unwrap());
            let a = ObjectId { object_index: 89 };
            let b = ObjectId { object_index: 90 };
            crate::runtime::vm::block_region::publish_committed_struct_object(
                &tx_log_path,
                0x813,
                a.object_index,
                1,
                12,
                &[11, 0],
            )
            .unwrap();
            crate::runtime::vm::block_region::publish_committed_struct_object(
                &tx_log_path,
                0x814,
                b.object_index,
                1,
                12,
                &[22, 0],
            )
            .unwrap();
            crate::runtime::vm::block_region::publish_committed_global_object_root(
                &tx_log_path,
                0x815,
                b.object_index,
            )
            .unwrap();
            (a, b)
        };
        #[cfg(not(feature = "transaction-address-offset"))]
        let (object_a, object_b) = {
            let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64).unwrap();
            let mut state = TransactionState::new_for_test_with_durable_log(
                TransactionId::from_raw(0x813),
                durable_log,
            );
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let mut objects = ObjectTable::default();
            let object_a = objects
                .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                    0x8130,
                    813,
                    1,
                    vec![ObjectValue::I32(1)],
                )
                .unwrap();

            state.acquire_object_write(&mut objects, object_a).unwrap();
            state
                .stage_struct_field(&mut objects, object_a, 0, ObjectValue::I32(11))
                .unwrap();
            state
                .stage_global(0, GlobalSnapshot::GcRef(0x8130))
                .unwrap();
            let initial_txid =
                u32::try_from(state.active_transaction_required_raw().unwrap()).unwrap();
            commit_active_file_backed_publications_for_test(initial_txid, &mut objects, &mut state)
                .unwrap();
            // A Store keeps its stream across transactions, so B would share
            // A's data chunk. Write B from another stream to leave A's chunk
            // wholly dead.
            state.release_held_log_segment_for_test().unwrap();

            let second_tx = state.begin().unwrap();
            let object_b = objects
                .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                    0x8131,
                    814,
                    2,
                    vec![ObjectValue::I32(2)],
                )
                .unwrap();
            state.acquire_object_write(&mut objects, object_b).unwrap();
            state
                .stage_struct_field(&mut objects, object_b, 0, ObjectValue::I32(22))
                .unwrap();
            state
                .stage_global(0, GlobalSnapshot::GcRef(0x8131))
                .unwrap();
            commit_active_file_backed_publications_for_test(
                u32::try_from(second_tx.as_raw()).unwrap(),
                &mut objects,
                &mut state,
            )
            .unwrap();
            drop(state);

            (object_a, object_b)
        };

        let (recovered, object_winners) =
            inspect_file_backed_object_publications_for_test(&tx_log_path).unwrap();
        let object_a_winner =
            recovered_object_winner_by_id_for_test(&object_winners, object_a).clone();
        let (retired_chunk_start, retired_generation) =
            file_backed_recovered_chunk_meta_for_test(&tx_log_path, &object_a_winner).unwrap();

        let mut rebuilt = ObjectTable::default();
        let report = rebuilt
            .rebuild_reachable_from_recovery_with_source_for_test(
                &recovered.type_layouts,
                &object_winners,
                &recovered.root_object_ids,
                recovered_mapped_source_for_test(&recovered),
            )
            .unwrap();
        let reachable = recovered.materialize_reachable_objects().unwrap();
        assert_eq!(
            reachable
                .iter()
                .map(|w| ObjectId {
                    object_index: w.object_id
                })
                .collect::<BTreeSet<_>>(),
            report.mark.reachable
        );
        assert_eq!(report.mark.reachable, object_set([object_b]));
        assert_eq!(report.mark.unreachable_persistent, object_set([object_a]));

        let retired =
            retire_unreachable_object_chunks_for_test(&tx_log_path, &[object_a.object_index])
                .unwrap();
        assert_eq!(retired, vec![retired_chunk_start]);

        let object_c = ObjectId { object_index: 91 };
        crate::runtime::vm::block_region::publish_committed_struct_object(
            &tx_log_path,
            91,
            object_c.object_index,
            1,
            12,
            &[3, 4],
        )
        .unwrap();

        let (mut republished, reachable_winners) =
            recover_file_backed_recovery_inputs_for_test(&tx_log_path).unwrap();
        assert_eq!(republished.root_object_ids, vec![object_b.object_index]);
        assert_eq!(reachable_winners.len(), 1);
        assert_eq!(reachable_winners[0].object_id, object_b.object_index);
        assert!(
            reachable_winners
                .iter()
                .all(|w| w.object_id != object_a.object_index)
        );
        // Explicit test-only selection for physical address inspection: C was
        // published without a root. Do not validate A's deliberately retired body.
        republished.root_object_ids = vec![object_c.object_index];
        let republished_winners = republished.materialize_reachable_objects().unwrap();
        let object_c_winner =
            recovered_object_winner_by_id_for_test(&republished_winners, object_c);
        let (reused_chunk_start, reused_generation) =
            file_backed_recovered_chunk_meta_for_test(&tx_log_path, object_c_winner).unwrap();

        assert_eq!(reused_chunk_start, retired_chunk_start);
        assert_eq!(reused_generation, retired_generation + 1);
    }

    #[test]
    fn file_backed_persistent_gc_keeps_mixed_live_dead_object_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let tx_log_path = dir.path().join("persistent-gc-mixed-chunk.bin");
        let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64).unwrap();
        let mut state = TransactionState::new_for_test_with_durable_log(
            TransactionId::from_raw(0x814),
            durable_log,
        );
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut objects = ObjectTable::default();
        let live = objects
            .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                0x8140,
                814,
                1,
                vec![ObjectValue::I32(1)],
            )
            .unwrap();
        let dead = objects
            .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                0x8141,
                814,
                2,
                vec![ObjectValue::I32(2)],
            )
            .unwrap();

        state.acquire_object_write(&mut objects, live).unwrap();
        state
            .stage_struct_field(&mut objects, live, 0, ObjectValue::I32(11))
            .unwrap();
        state.acquire_object_write(&mut objects, dead).unwrap();
        state
            .stage_struct_field(&mut objects, dead, 0, ObjectValue::I32(22))
            .unwrap();
        state
            .stage_global(0, GlobalSnapshot::GcRef(0x8140))
            .unwrap();
        let initial_txid = u32::try_from(state.active_transaction_required_raw().unwrap()).unwrap();
        commit_active_file_backed_publications_for_test(initial_txid, &mut objects, &mut state)
            .unwrap();
        drop(state);

        let (recovered, object_winners) =
            inspect_file_backed_object_publications_for_test(&tx_log_path).unwrap();
        let live_winner = recovered_object_winner_by_id_for_test(&object_winners, live);
        let dead_winner = recovered_object_winner_by_id_for_test(&object_winners, dead);
        let (live_chunk_start, _) =
            file_backed_recovered_chunk_meta_for_test(&tx_log_path, live_winner).unwrap();
        let (dead_chunk_start, _) =
            file_backed_recovered_chunk_meta_for_test(&tx_log_path, dead_winner).unwrap();
        assert_eq!(live_chunk_start, dead_chunk_start);

        let mut rebuilt = ObjectTable::default();
        let report = rebuilt
            .rebuild_reachable_from_recovery_with_source_for_test(
                &recovered.type_layouts,
                &object_winners,
                &recovered.root_object_ids,
                recovered_mapped_source_for_test(&recovered),
            )
            .unwrap();
        let reachable = recovered.materialize_reachable_objects().unwrap();
        assert_eq!(
            reachable
                .iter()
                .map(|w| ObjectId {
                    object_index: w.object_id
                })
                .collect::<BTreeSet<_>>(),
            report.mark.reachable
        );
        assert_eq!(report.mark.reachable, object_set([live]));
        assert_eq!(report.mark.unreachable_persistent, object_set([dead]));

        let retired =
            retire_unreachable_object_chunks_for_test(&tx_log_path, &[dead.object_index]).unwrap();
        assert!(retired.is_empty());
    }

    #[test]
    fn file_backed_persistent_gc_evacuates_objects_and_keeps_current_root_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let tx_log_path = dir.path().join("persistent-gc-evacuate-mixed.bin");
        let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64).unwrap();
        let mut state = TransactionState::new_for_test_with_durable_log(
            TransactionId::from_raw(0x900),
            durable_log,
        );
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut objects = ObjectTable::default();
        let live = objects
            .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                0x9000,
                900,
                1,
                vec![ObjectValue::I32(1)],
            )
            .unwrap();
        let dead = objects
            .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                0x9001,
                900,
                2,
                vec![ObjectValue::I32(2)],
            )
            .unwrap();

        state.acquire_object_write(&mut objects, live).unwrap();
        state
            .stage_struct_field(&mut objects, live, 0, ObjectValue::I32(11))
            .unwrap();
        state.acquire_object_write(&mut objects, dead).unwrap();
        state
            .stage_struct_field(&mut objects, dead, 0, ObjectValue::I32(22))
            .unwrap();
        state
            .stage_global(0, GlobalSnapshot::GcRef(0x9000))
            .unwrap();
        commit_active_file_backed_publications_for_test(0x900, &mut objects, &mut state).unwrap();

        let (before_recovered, before_winners) =
            inspect_file_backed_object_publications_with_runtime_for_test(
                &tx_log_path,
                state.shared_region_runtime_for_publication(),
            )
            .unwrap();
        let live_before = recovered_object_winner_by_id_for_test(&before_winners, live).clone();
        let dead_before = recovered_object_winner_by_id_for_test(&before_winners, dead).clone();
        let (old_chunk, old_generation) = file_backed_recovered_chunk_meta_with_runtime_for_test(
            &tx_log_path,
            &live_before,
            state.shared_region_runtime_for_publication(),
        )
        .unwrap();
        assert_eq!(
            old_chunk,
            file_backed_recovered_chunk_meta_with_runtime_for_test(
                &tx_log_path,
                &dead_before,
                state.shared_region_runtime_for_publication()
            )
            .unwrap()
            .0
        );

        let mut rebuilt = ObjectTable::default();
        let report = rebuilt
            .rebuild_reachable_from_recovery_with_source_for_test(
                &before_recovered.type_layouts,
                &before_winners,
                &before_recovered.root_object_ids,
                recovered_mapped_source_for_test(&before_recovered),
            )
            .unwrap();
        let reachable = before_recovered.materialize_reachable_objects().unwrap();
        assert_eq!(
            reachable
                .iter()
                .map(|w| ObjectId {
                    object_index: w.object_id
                })
                .collect::<BTreeSet<_>>(),
            report.mark.reachable
        );
        assert_eq!(report.mark.reachable, object_set([live]));
        assert_eq!(report.mark.unreachable_persistent, object_set([dead]));

        let runtime = state
            .shared_region_runtime_for_publication()
            .or_else(|| state.fixture_publication_runtime_for_test())
            .unwrap()
            .clone();
        runtime
            .install_recovered_type_layouts(&before_recovered.type_layouts)
            .unwrap();
        runtime
            .observe_recovered_object_versions(
                before_recovered
                    .committed_object_floors()
                    .unwrap()
                    .1
                    .into_iter()
                    .map(|(object_index, version)| (ObjectId { object_index }, version)),
            )
            .unwrap();
        state.set_shared_region_runtime(Some(runtime));
        if matches!(
            <super::SelectedAddressing as super::Addressing>::KIND,
            super::TransactionAddressingMode::PersistentOffset
        ) {
            // Object-table copying is a different operation from native
            // offset collection. Refusal must preserve both the live address
            // and the mixed chunk, including its unreachable neighbour.
            let image_before = std::fs::read(&tx_log_path).unwrap();
            let payload_before = objects.payload(live).unwrap();
            let error = state
                .compact_persistent_object_chunks_for_test(&mut objects, &report)
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("explicit object-table compaction is unsupported")
            );
            assert_eq!(std::fs::read(&tx_log_path).unwrap(), image_before);
            assert_eq!(objects.payload(live).unwrap(), payload_before);
            drop(state);
            drop(objects);
            drop(rebuilt);
            let (after, winners) =
                inspect_file_backed_object_publications_for_test(&tx_log_path).unwrap();
            assert_eq!(after.root_object_ids, vec![live.object_index]);
            assert_eq!(winners, before_winners);
            assert!(
                retire_unreachable_object_chunks_for_test(&tx_log_path, &[dead.object_index])
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(after.materialize_reachable_objects().unwrap().len(), 1);
            return;
        }
        let compact = state
            .compact_persistent_object_chunks_for_test(&mut objects, &report)
            .unwrap();
        assert_eq!(compact.copied_objects, vec![live]);
        assert!(compact.retired_chunks.is_empty());
        // Compaction is finished. Release its execution runtime and resident
        // source holders before the fresh recovery/physical-publication checks.
        drop(state);
        drop(objects);
        drop(rebuilt);

        let (after_recovered, after_winners) =
            inspect_file_backed_object_publications_for_test(&tx_log_path).unwrap();
        assert_eq!(after_recovered.root_object_ids, vec![live.object_index]);
        let live_after = recovered_object_winner_by_id_for_test(&after_winners, live);
        assert!(
            after_winners
                .iter()
                .any(|winner| winner.object_id == dead.object_index)
        );
        assert!(live_after.version > live_before.version);
        let (new_chunk, new_generation) =
            file_backed_recovered_chunk_meta_for_test(&tx_log_path, live_after).unwrap();
        assert_ne!(new_chunk, old_chunk);
        assert_eq!(new_generation, old_generation);

        let object_c = ObjectId { object_index: 901 };
        crate::runtime::vm::block_region::publish_committed_struct_object(
            &tx_log_path,
            901,
            object_c.object_index,
            1,
            12,
            &[3, 4],
        )
        .unwrap();
        let (reused_recovered, reused_winners) =
            inspect_file_backed_object_publications_for_test(&tx_log_path).unwrap();
        assert_eq!(reused_recovered.root_object_ids, vec![live.object_index]);
        let object_c_winner = recovered_object_winner_by_id_for_test(&reused_winners, object_c);
        let (reused_chunk, _) =
            file_backed_recovered_chunk_meta_for_test(&tx_log_path, object_c_winner).unwrap();
        assert_ne!(reused_chunk, old_chunk);
    }

    #[test]
    fn persistent_gc_compaction_crash_before_lp_keeps_old_winner() {
        let dir = tempfile::tempdir().unwrap();
        let tx_log_path = dir.path().join("persistent-gc-crash-before-lp.bin");
        let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64).unwrap();
        let mut state = TransactionState::new_for_test_with_durable_log(
            TransactionId::from_raw(0x920),
            durable_log,
        );
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut objects = ObjectTable::default();
        let live = objects
            .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                0x9200,
                920,
                1,
                vec![ObjectValue::I32(1)],
            )
            .unwrap();
        let dead = objects
            .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                0x9201,
                920,
                2,
                vec![ObjectValue::I32(2)],
            )
            .unwrap();

        state.acquire_object_write(&mut objects, live).unwrap();
        state
            .stage_struct_field(&mut objects, live, 0, ObjectValue::I32(11))
            .unwrap();
        state.acquire_object_write(&mut objects, dead).unwrap();
        state
            .stage_struct_field(&mut objects, dead, 0, ObjectValue::I32(22))
            .unwrap();
        state
            .stage_global(0, GlobalSnapshot::GcRef(0x9200))
            .unwrap();
        commit_active_file_backed_publications_for_test(0x920, &mut objects, &mut state).unwrap();

        let (_, before_winners) = recover_file_backed_recovery_inputs_with_runtime_for_test(
            &tx_log_path,
            state.shared_region_runtime_for_publication(),
        )
        .unwrap();
        let live_before = recovered_object_winner_by_id_for_test(&before_winners, live).clone();
        let (old_chunk, _) = file_backed_recovered_chunk_meta_with_runtime_for_test(
            &tx_log_path,
            &live_before,
            state.shared_region_runtime_for_publication(),
        )
        .unwrap();

        state.begin().unwrap();
        let publication = objects
            .persistent_gc_copy_publication_for_test(live)
            .unwrap();
        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        let marker = state
            .publish_object_publications_before_commit(
                publication_stream,
                publication_txid,
                &objects,
                &[publication],
            )
            .unwrap()
            .unwrap();
        let _ = marker;
        drop(state);

        let (_, after_winners) =
            recover_file_backed_recovery_inputs_for_test(&tx_log_path).unwrap();
        let live_after = recovered_object_winner_by_id_for_test(&after_winners, live);
        let (after_chunk, _) =
            file_backed_recovered_chunk_meta_for_test(&tx_log_path, live_after).unwrap();
        assert_eq!(live_after.version, live_before.version);
        assert_eq!(after_chunk, old_chunk);
    }

    #[test]
    fn persistent_gc_compaction_crash_after_lp_before_retirement_uses_copy() {
        let dir = tempfile::tempdir().unwrap();
        let tx_log_path = dir.path().join("persistent-gc-crash-after-lp.bin");
        let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64).unwrap();
        let mut state = TransactionState::new_for_test_with_durable_log(
            TransactionId::from_raw(0x930),
            durable_log,
        );
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut objects = ObjectTable::default();
        let live = objects
            .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                0x9300,
                930,
                1,
                vec![ObjectValue::I32(1)],
            )
            .unwrap();
        let dead = objects
            .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                0x9301,
                930,
                2,
                vec![ObjectValue::I32(2)],
            )
            .unwrap();

        state.acquire_object_write(&mut objects, live).unwrap();
        state
            .stage_struct_field(&mut objects, live, 0, ObjectValue::I32(11))
            .unwrap();
        state.acquire_object_write(&mut objects, dead).unwrap();
        state
            .stage_struct_field(&mut objects, dead, 0, ObjectValue::I32(22))
            .unwrap();
        state
            .stage_global(0, GlobalSnapshot::GcRef(0x9300))
            .unwrap();
        commit_active_file_backed_publications_for_test(0x930, &mut objects, &mut state).unwrap();

        let (_, before_winners) = recover_file_backed_recovery_inputs_with_runtime_for_test(
            &tx_log_path,
            state.shared_region_runtime_for_publication(),
        )
        .unwrap();
        let live_before = recovered_object_winner_by_id_for_test(&before_winners, live).clone();
        let (old_chunk, old_generation) = file_backed_recovered_chunk_meta_with_runtime_for_test(
            &tx_log_path,
            &live_before,
            state.shared_region_runtime_for_publication(),
        )
        .unwrap();

        // Production compaction writes copies on its own GC segment
        // (`prepare_maintenance_publication`). This fixture drives the copy
        // through a user transaction, so give it a fresh stream rather than
        // the held one whose tail chunk is the one being evacuated.
        state.release_held_log_segment_for_test().unwrap();
        state.begin().unwrap();
        let publication = objects
            .persistent_gc_copy_publication_for_test(live)
            .unwrap();
        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        let marker = state
            .publish_object_publications_before_commit(
                publication_stream,
                publication_txid,
                &objects,
                &[publication],
            )
            .unwrap()
            .unwrap();
        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        state
            .publish_commit_lp(publication_stream, publication_txid, marker)
            .unwrap();
        drop(state);

        let (_, after_winners) =
            recover_file_backed_recovery_inputs_for_test(&tx_log_path).unwrap();
        let live_after = recovered_object_winner_by_id_for_test(&after_winners, live);
        let (new_chunk, _) =
            file_backed_recovered_chunk_meta_for_test(&tx_log_path, live_after).unwrap();
        let region = crate::runtime::vm::block_region::FileBackedMemoryBlockRegion::open_for_test(
            &tx_log_path,
        )
        .unwrap();

        assert!(live_after.version > live_before.version);
        assert_ne!(new_chunk, old_chunk);
        assert_eq!(region.block_generation(old_chunk).unwrap(), old_generation);
    }

    #[test]
    fn pre_gc_object_recovery_closure_file_backed_root_replacement_and_table_roots() {
        let dir = tempfile::tempdir().unwrap();
        let tx_log_path = dir.path().join("pre-gc-root-closure.bin");
        let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64).unwrap();
        let mut state = TransactionState::new_for_test_with_durable_log(
            TransactionId::from_raw(811),
            durable_log,
        );
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut objects = ObjectTable::default();

        let old_global_root = objects
            .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                0x8110,
                811,
                1,
                vec![ObjectValue::I32(1)],
            )
            .unwrap();
        let new_global_root = objects
            .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                0x8111,
                811,
                2,
                vec![ObjectValue::I32(2)],
            )
            .unwrap();
        let table_root = objects
            .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                0x8112,
                811,
                3,
                vec![ObjectValue::I32(3)],
            )
            .unwrap();

        state
            .acquire_object_write(&mut objects, old_global_root)
            .unwrap();
        state
            .stage_struct_field(&mut objects, old_global_root, 0, ObjectValue::I32(11))
            .unwrap();
        state
            .acquire_object_write(&mut objects, new_global_root)
            .unwrap();
        state
            .stage_struct_field(&mut objects, new_global_root, 0, ObjectValue::I32(22))
            .unwrap();
        state
            .acquire_object_write(&mut objects, table_root)
            .unwrap();
        state
            .stage_struct_field(&mut objects, table_root, 0, ObjectValue::I32(33))
            .unwrap();
        state
            .stage_global(0, GlobalSnapshot::GcRef(0x8110))
            .unwrap();
        state
            .stage_table_element_owned(None, 4, 7, TableElementSnapshot::GcRef(0x8112))
            .unwrap();
        commit_active_file_backed_publications_for_test(811, &mut objects, &mut state).unwrap();

        let second_tx = state.begin().unwrap();
        state
            .stage_global(0, GlobalSnapshot::GcRef(0x8111))
            .unwrap();
        commit_active_file_backed_publications_for_test(
            u32::try_from(second_tx.as_raw()).unwrap(),
            &mut objects,
            &mut state,
        )
        .unwrap();
        drop(state);

        let (recovered_region, object_winners) =
            inspect_file_backed_object_publications_for_test(&tx_log_path).unwrap();
        let recovered_roots = recovered_region
            .root_object_ids
            .iter()
            .copied()
            .map(|object_index| ObjectId { object_index })
            .collect::<BTreeSet<_>>();
        assert_eq!(recovered_roots, object_set([new_global_root, table_root]));

        let mut rebuilt = ObjectTable::default();
        let report = rebuilt
            .rebuild_reachable_from_recovery_with_source_for_test(
                &recovered_region.type_layouts,
                &object_winners,
                &recovered_region.root_object_ids,
                recovered_mapped_source_for_test(&recovered_region),
            )
            .unwrap();

        let reachable = recovered_region.materialize_reachable_objects().unwrap();
        assert_eq!(
            reachable
                .iter()
                .map(|w| ObjectId {
                    object_index: w.object_id
                })
                .collect::<BTreeSet<_>>(),
            report.mark.reachable
        );
        assert_eq!(
            report.mark.reachable,
            object_set([new_global_root, table_root])
        );
        assert!(
            report
                .skipped_unreachable_winners
                .contains(&old_global_root.object_index)
        );
        assert_eq!(
            rebuilt.payload(new_global_root).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(22)])
        );
        assert_eq!(
            rebuilt.payload(table_root).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(33)])
        );
        assert!(rebuilt.payload(old_global_root).is_err());
        assert_eq!(rebuilt.live_count(), 2);
    }
}

mod file_backed_mixed_tmemory_object_recovery {
    use super::*;

    #[test]
    fn pre_gc_object_recovery_closure_mixed_object_linear_memory_transaction_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let tmemory_path = dir.path().join("tmemory.bin");
        let tx_log_path = dir.path().join("tx-log.bin");
        let mut tmemory = crate::runtime::vm::TMemory::new(
            TransactionConfig::with_file_backed_tmemory_path(tmemory_path.clone()).unwrap(),
            1,
            Some(1),
        )
        .unwrap();
        let old_granule = vec![0x11; TMEMORY_GRANULE_SIZE];
        let new_granule = vec![0x22; TMEMORY_GRANULE_SIZE];
        tmemory
            .commit_staged_tmemory_granule(0, &old_granule)
            .unwrap();

        let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64).unwrap();
        let mut state = TransactionState::new_for_test_with_durable_log(
            TransactionId::from_raw(
                if matches!(
                    <super::SelectedAddressing as super::Addressing>::KIND,
                    super::TransactionAddressingMode::PersistentOffset
                ) {
                    300
                } else {
                    301
                },
            ),
            durable_log,
        );
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut objects = ObjectTable::default();
        let object = objects
            .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                0xA01,
                301,
                1,
                vec![ObjectValue::I32(
                    if matches!(
                        <super::SelectedAddressing as super::Addressing>::KIND,
                        super::TransactionAddressingMode::PersistentOffset
                    ) {
                        0
                    } else {
                        1
                    },
                )],
            )
            .unwrap();
        let layout_id = objects.live_slot(object).unwrap().type_layout_id;

        #[cfg(feature = "transaction-address-offset")]
        let commit_txid = {
            // The recovered version-2 assertion below needs an actual durable
            // predecessor. A private allocation's local counter is not a
            // reservation in the shared native record-version allocator.
            state.prepare_publication_for_test().unwrap();
            state.acquire_object_write(&mut objects, object).unwrap();
            state
                .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(1))
                .unwrap();
            commit_active_file_backed_publications_for_test(300, &mut objects, &mut state).unwrap();
            let runtime = state
                .shared_region_runtime_for_publication()
                .unwrap()
                .clone();
            let transaction = state.begin_with_region_runtime(&runtime).unwrap();
            u32::try_from(transaction.as_raw()).unwrap()
        };
        #[cfg(not(feature = "transaction-address-offset"))]
        let commit_txid = 301;

        let undo = tmemory
            .prepare_tmemory_undo_record(Some(7), 0, 0, &new_granule)
            .unwrap();
        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        state
            .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
            .unwrap();
        tmemory
            .commit_staged_tmemory_granule(0, &new_granule)
            .unwrap();

        state.acquire_object_write(&mut objects, object).unwrap();
        state
            .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(9))
            .unwrap();
        state.stage_global(0, GlobalSnapshot::GcRef(0xA01)).unwrap();
        commit_active_file_backed_publications_for_test(commit_txid, &mut objects, &mut state)
            .unwrap();
        drop(state);

        let recovered = TxDurableLog::recover_file_backed_for_test(&tx_log_path).unwrap();
        assert!(recovered.tmemory_undo_rollbacks.is_empty());
        tmemory
            .apply_file_backed_recovered_tmemory_undo_rollbacks_for_test(
                recovered.tmemory_undo_rollbacks,
            )
            .unwrap();
        assert_eq!(
            tmemory.read_committed(0..TMEMORY_GRANULE_SIZE).unwrap(),
            new_granule
        );
        let tmemory_file = std::fs::read(&tmemory_path).unwrap();
        assert_eq!(
            &tmemory_file[..TMEMORY_GRANULE_SIZE],
            new_granule.as_slice()
        );

        let rebuilt = recover_file_backed_objects_from_path_for_test(&tx_log_path).unwrap();
        assert_eq!(rebuilt.object_winners.len(), 1);
        assert_eq!(rebuilt.object_winners[0].object_id, object.object_index);
        assert_eq!(rebuilt.object_winners[0].type_layout_id, layout_id);
        assert_eq!(
            rebuilt.rebuilt.payload(object).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(9)])
        );
        assert_eq!(
            rebuilt.rebuilt.live_slot(object).unwrap().type_layout_id,
            layout_id
        );
        assert_eq!(
            rebuilt
                .rebuilt
                .pending_publication_for_test(object)
                .unwrap()
                .version,
            2
        );
    }

    #[test]
    fn loose_end_rolls_back_tmemory_and_drops_object_publication() {
        let dir = tempfile::tempdir().unwrap();
        let tmemory_path = dir.path().join("tmemory.bin");
        let tx_log_path = dir.path().join("tx-log.bin");
        let mut tmemory = crate::runtime::vm::TMemory::new(
            TransactionConfig::with_file_backed_tmemory_path(tmemory_path.clone()).unwrap(),
            1,
            Some(1),
        )
        .unwrap();
        let old_granule = vec![0x33; TMEMORY_GRANULE_SIZE];
        let new_granule = vec![0x44; TMEMORY_GRANULE_SIZE];
        tmemory
            .commit_staged_tmemory_granule(0, &old_granule)
            .unwrap();

        let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64).unwrap();
        let mut state = TransactionState::new_for_test_with_durable_log(
            TransactionId::from_raw(302),
            durable_log,
        );
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut objects = ObjectTable::default();
        let object = objects
            .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
                0xA02,
                302,
                2,
                vec![ObjectValue::I32(1)],
            )
            .unwrap();

        let undo = tmemory
            .prepare_tmemory_undo_record(Some(7), 0, 0, &new_granule)
            .unwrap();
        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        state
            .publish_tmemory_undo_before_in_place_write(publication_stream, publication_txid, &undo)
            .unwrap();
        tmemory
            .commit_staged_tmemory_granule(0, &new_granule)
            .unwrap();

        state.acquire_object_write(&mut objects, object).unwrap();
        state
            .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(9))
            .unwrap();
        let mut publications = Vec::new();
        assert!(
            state
                .commit_object_payloads_into(&mut objects, &mut publications)
                .unwrap()
        );
        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        state
            .publish_object_publications_before_commit(
                publication_stream,
                publication_txid,
                &objects,
                &publications,
            )
            .unwrap();
        drop(state);

        let recovered = TxDurableLog::recover_file_backed_for_test(&tx_log_path).unwrap();
        assert_eq!(recovered.tmemory_undo_rollbacks.len(), 1);
        assert!(recovered.object_winners.is_empty());
        tmemory
            .apply_file_backed_recovered_tmemory_undo_rollbacks_for_test(
                recovered.tmemory_undo_rollbacks,
            )
            .unwrap();
        assert_eq!(
            tmemory.read_committed(0..TMEMORY_GRANULE_SIZE).unwrap(),
            old_granule
        );
        let tmemory_file = std::fs::read(&tmemory_path).unwrap();
        assert_eq!(
            &tmemory_file[..TMEMORY_GRANULE_SIZE],
            old_granule.as_slice()
        );

        let object_winners = crate::runtime::vm::block_region::reopen_and_recover_file_backed_object_winners_for_test(
                &tx_log_path,
            )
            .unwrap();
        assert!(object_winners.is_empty());
    }
}

#[test]
fn transaction_state_does_not_duplicate_persisted_layout_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tx-log.bin");
    let durable_log = TxDurableLog::create_file_backed(&path, 32).unwrap();
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(20), durable_log);
    let mut objects = ObjectTable::default();
    let layout = type_layout::PersistentTypeLayout::Struct {
        id: type_layout::TypeLayoutId::new(102).unwrap(),
        fingerprint: 0x0102_0000_0000_0002,
        body_size: 16,
        fields: vec![type_layout::StructTraceField {
            field_index: 0,
            field_offset: 0,
            value_size: 8,
            kind: type_layout::TraceSlotKind::Scalar,
        }],
    };
    objects.register_type_layout(layout.clone()).unwrap();

    for (object_id, version, value) in [(41, 7, 9), (42, 8, 10)] {
        let publication = persist::PendingPublication::persistent_object(
            crate::runtime::vm::PackedGranuleDomain::TStruct,
            object_id,
            version,
            layout.id().get(),
            encode_object_record_for_test(
                object_id,
                version,
                layout.id().get(),
                &ObjectPayload::Struct(vec![ObjectValue::I32(value)]),
            )
            .unwrap(),
        )
        .unwrap();

        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        state
            .publish_object_publications_before_commit(
                publication_stream,
                publication_txid,
                &objects,
                &[publication],
            )
            .unwrap();
    }
    drop(state);

    let region =
        crate::runtime::vm::block_region::FileBackedMemoryBlockRegion::open_for_test(&path)
            .unwrap();
    let registry = region.load_type_layout_metadata().unwrap();
    let layouts = registry.iter().cloned().collect::<Vec<_>>();

    assert_eq!(layouts, vec![layout]);
}

mod model_mixed_participants {
    use super::*;
    use proptest::prelude::*;
    use proptest::test_runner::{Config, RngSeed, TestCaseError, TestRunner};

    #[derive(Clone, Debug, Default, Eq, PartialEq)]
    struct ModelWorld {
        tmemory_granules: BTreeMap<u32, u8>,
        object_fields: BTreeMap<u64, i32>,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct ModelTMemoryWrite {
        granule: u32,
        old_byte: u8,
        new_byte: u8,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct ModelObjectWrite {
        object_id: u64,
        old_value: i32,
        new_value: i32,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct MixedModelCase {
        tmemory_writes: Vec<ModelTMemoryWrite>,
        object_writes: Vec<ModelObjectWrite>,
        committed: bool,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct ActualMixedWorld {
        world: ModelWorld,
        object_winner_count: usize,
    }

    impl MixedModelCase {
        fn expected_world(&self) -> ModelWorld {
            let tmemory_granules = self
                .tmemory_writes
                .iter()
                .map(|write| {
                    (
                        write.granule,
                        if self.committed {
                            write.new_byte
                        } else {
                            write.old_byte
                        },
                    )
                })
                .collect();
            let object_fields = if self.committed {
                self.object_writes
                    .iter()
                    .map(|write| (write.object_id, write.new_value))
                    .collect()
            } else {
                BTreeMap::new()
            };
            ModelWorld {
                tmemory_granules,
                object_fields,
            }
        }
    }

    fn repeated_granule(byte: u8) -> Vec<u8> {
        vec![byte; TMEMORY_GRANULE_SIZE]
    }

    fn file_backed_granule_byte(bytes: &[u8], granule: u32) -> Result<u8> {
        let granule = usize::try_from(granule)
            .context("tmemory model granule index does not fit host usize")?;
        let start = granule
            .checked_mul(TMEMORY_GRANULE_SIZE)
            .context("tmemory model granule start overflow")?;
        let end = start
            .checked_add(TMEMORY_GRANULE_SIZE)
            .context("tmemory model granule end overflow")?;
        ensure!(
            end <= bytes.len(),
            "tmemory model granule range is out of bounds"
        );
        let first = *bytes[start..end]
            .first()
            .context("tmemory model granule is unexpectedly empty")?;
        ensure!(
            bytes[start..end].iter().all(|byte| *byte == first),
            "tmemory model expected one repeated byte per granule"
        );
        Ok(first)
    }

    fn model_case_strategy() -> impl Strategy<Value = MixedModelCase> {
        (
            prop::collection::vec(any::<bool>(), 3)
                .prop_filter("must write at least one tmemory granule", |flags| {
                    flags.iter().any(|flag| *flag)
                }),
            prop::collection::vec(
                (any::<u8>(), any::<u8>())
                    .prop_filter("old and new tmemory bytes must differ", |(old, new)| {
                        old != new
                    }),
                3,
            ),
            prop::collection::vec(any::<bool>(), 2),
            prop::collection::vec((0i32..=9, 10i32..=19), 2),
            any::<bool>(),
        )
            .prop_map(
                |(tmemory_flags, tmemory_bytes, object_flags, object_values, committed)| {
                    let tmemory_writes = tmemory_flags
                        .into_iter()
                        .zip(tmemory_bytes)
                        .enumerate()
                        .filter_map(|(granule, (selected, (old_byte, new_byte)))| {
                            selected.then_some(ModelTMemoryWrite {
                                granule: u32::try_from(granule).unwrap(),
                                old_byte,
                                new_byte,
                            })
                        })
                        .collect();
                    let object_writes = object_flags
                        .into_iter()
                        .zip(object_values)
                        .enumerate()
                        .filter_map(|(object_id, (selected, (old_value, new_value)))| {
                            selected.then_some(ModelObjectWrite {
                                object_id: u64::try_from(object_id).unwrap(),
                                old_value,
                                new_value,
                            })
                        })
                        .collect();
                    MixedModelCase {
                        tmemory_writes,
                        object_writes,
                        committed,
                    }
                },
            )
    }

    fn run_mixed_model_case(case: &MixedModelCase) -> Result<ActualMixedWorld> {
        let outcome = (|| -> Result<ActualMixedWorld> {
            let dir = tempfile::tempdir()?;
            let tmemory_path = dir.path().join("tmemory.bin");
            let tx_log_path = dir.path().join("tx-log.bin");
            let mut tmemory = crate::runtime::vm::TMemory::new(
                TransactionConfig::with_file_backed_tmemory_path(tmemory_path.clone()).unwrap(),
                1,
                Some(1),
            )?;

            for write in &case.tmemory_writes {
                tmemory.commit_staged_tmemory_granule(
                    u64::from(write.granule),
                    &repeated_granule(write.old_byte),
                )?;
            }

            let mut state = file_backed_fixture_state_for_test(
                &tx_log_path,
                64,
                TransactionId::from_raw(71),
                None,
            )?;
            let mut objects = ObjectTable::default();
            let mut object_handles = Vec::new();
            for object_id in 0..2u64 {
                let object = objects.allocate_persistent_struct_for_gc_ref(
                    u32::try_from(0x200 + object_id)
                        .context("object model gc ref does not fit u32")?,
                    vec![ObjectValue::I32(0)],
                )?;
                assert_eq!(object.object_index, object_id);
                object_handles.push(object);
            }
            for write in &case.object_writes {
                let handle = object_handles
                    .get(
                        usize::try_from(write.object_id)
                            .context("object model id does not fit host usize")?,
                    )
                    .copied()
                    .context("object model id is outside the prepared object slots")?;
                objects.update_payload(
                    handle,
                    ObjectPayload::Struct(vec![ObjectValue::I32(write.old_value)]),
                )?;
            }

            let mut final_marker = None;
            for write in &case.tmemory_writes {
                let new_granule = repeated_granule(write.new_byte);
                let (publication_stream, publication_txid) =
                    state.prepare_publication_for_test().unwrap();
                let marker = state.publish_tmemory_undo_before_in_place_write(
                    publication_stream,
                    publication_txid,
                    &tmemory.prepare_tmemory_undo_record(
                        Some(7),
                        0,
                        u64::from(write.granule),
                        &new_granule,
                    )?,
                )?;
                tmemory.commit_staged_tmemory_granule(u64::from(write.granule), &new_granule)?;
                final_marker = Some(marker);
            }

            for write in &case.object_writes {
                let handle = object_handles
                    .get(
                        usize::try_from(write.object_id)
                            .context("object model id does not fit host usize")?,
                    )
                    .copied()
                    .context("object model id is outside the prepared object slots")?;
                state.acquire_object_write(&mut objects, handle)?;
                state.stage_struct_field(
                    &mut objects,
                    handle,
                    0,
                    ObjectValue::I32(write.new_value),
                )?;
            }

            let mut publications = Vec::new();
            state.commit_object_payloads_into(&mut objects, &mut publications)?;
            let (publication_stream, publication_txid) =
                state.prepare_publication_for_test().unwrap();
            if let Some(marker) = state.publish_object_publications_before_commit(
                publication_stream,
                publication_txid,
                &objects,
                &publications,
            )? {
                final_marker = Some(marker);
            }
            if case.committed {
                let (publication_stream, publication_txid) =
                    state.prepare_publication_for_test().unwrap();
                state.publish_commit_lp(
                    publication_stream,
                    publication_txid,
                    final_marker.context(
                        "mixed model case must publish at least one tmemory or object record",
                    )?,
                )?;
            }
            drop(state);

            let recovered = TxDurableLog::recover_file_backed_for_test(&tx_log_path)?;
            tmemory.apply_file_backed_recovered_tmemory_undo_rollbacks_for_test(
                recovered.tmemory_undo_rollbacks,
            )?;
            let tmemory_file = std::fs::read(&tmemory_path)?;
            let mut world = ModelWorld::default();
            for write in &case.tmemory_writes {
                world.tmemory_granules.insert(
                    write.granule,
                    file_backed_granule_byte(&tmemory_file, write.granule)?,
                );
            }

            // Publication/undo model oracle: inventory committed bodies without
            // asserting that every published object is a durable root.
            let (recovered_region, object_winners) =
                inspect_file_backed_object_publications_for_test(&tx_log_path)?;
            let object_winner_count = object_winners.len();
            let mut recovered_objects = ObjectTable::default();
            recovered_objects.rebuild_from_recovery_with_source_for_test(
                &recovered_region.type_layouts,
                &object_winners,
                recovered_mapped_source_for_test(&recovered_region),
            )?;
            for winner in &object_winners {
                let payload = recovered_objects.payload(ObjectId {
                    object_index: winner.object_id,
                })?;
                let ObjectPayload::Struct(fields) = payload else {
                    bail!("mixed model expected recovered object winner to be a struct");
                };
                let field = fields
                    .first()
                    .context("mixed model expected recovered object to have one field")?;
                let ObjectValue::I32(value) = field else {
                    bail!("mixed model expected recovered object field to be i32");
                };
                world.object_fields.insert(winner.object_id, *value);
            }

            Ok(ActualMixedWorld {
                world,
                object_winner_count,
            })
        })();
        clear_current_thread_transaction_for_test();
        outcome
    }

    #[test]
    fn model_mixed_file_backed_commit_matches_reference_world() {
        let case = MixedModelCase {
            tmemory_writes: vec![ModelTMemoryWrite {
                granule: 0,
                old_byte: 0x11,
                new_byte: 0x22,
            }],
            object_writes: vec![ModelObjectWrite {
                object_id: 0,
                old_value: 1,
                new_value: 9,
            }],
            committed: true,
        };

        let actual = run_mixed_model_case(&case).unwrap();

        assert_eq!(actual.world, case.expected_world());
        assert_eq!(actual.world.tmemory_granules.get(&0), Some(&0x22));
        assert_eq!(actual.world.object_fields.get(&0), Some(&9));
        assert_eq!(actual.object_winner_count, 1);
    }

    #[test]
    fn model_mixed_file_backed_loose_end_matches_reference_world() {
        let case = MixedModelCase {
            tmemory_writes: vec![ModelTMemoryWrite {
                granule: 0,
                old_byte: 0x33,
                new_byte: 0x44,
            }],
            object_writes: vec![ModelObjectWrite {
                object_id: 0,
                old_value: 1,
                new_value: 9,
            }],
            committed: false,
        };

        let actual = run_mixed_model_case(&case).unwrap();

        assert_eq!(actual.world, case.expected_world());
        assert_eq!(actual.world.tmemory_granules.get(&0), Some(&0x33));
        assert!(actual.world.object_fields.is_empty());
        assert_eq!(actual.object_winner_count, 0);
    }

    #[test]
    fn model_mixed_file_backed_generated_histories_match_reference_world() {
        let mut runner = TestRunner::new(Config {
            cases: 48,
            failure_persistence: None,
            max_shrink_iters: 256,
            rng_seed: RngSeed::Fixed(0x5eed_0003),
            ..Config::default()
        });

        runner
            .run(&model_case_strategy(), |case| {
                let actual = run_mixed_model_case(&case)
                    .map_err(|error| TestCaseError::fail(error.to_string()))?;
                prop_assert_eq!(actual.world, case.expected_world());
                if case.committed {
                    prop_assert_eq!(actual.object_winner_count, case.object_writes.len());
                } else {
                    prop_assert_eq!(actual.object_winner_count, 0);
                }
                Ok(())
            })
            .unwrap();
    }
}

mod transaction_active {
    use super::*;
    use std::fmt::Debug;
    use std::sync::{Arc, Mutex};

    fn assert_requires_active<T: Debug>(result: Result<T>) {
        let error = result.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("transaction operation requires an active transaction"),
            "{error:?}"
        );
    }

    fn observed_transaction_ids(observed: &Arc<Mutex<Vec<Option<u64>>>>) -> Vec<Option<u64>> {
        observed.lock().unwrap().clone()
    }

    fn assert_active_transaction_id(id: Option<u64>) {
        let Some(id) = id else {
            panic!("expected an active transaction id to be observed");
        };
        assert!(id > 0, "expected a nonzero active transaction id, got {id}");
    }

    fn observing_import(
        store: &mut crate::Store<()>,
        observed: Arc<Mutex<Vec<Option<u64>>>>,
    ) -> crate::Func {
        crate::Func::wrap(store, move || {
            observed
                .lock()
                .unwrap()
                .push(current_thread_transaction_for_test().map(TransactionId::as_raw));
        })
    }

    #[test]
    fn direct_transactional_operations_do_not_succeed_without_active_transaction() {
        clear_current_thread_transaction_for_test();
        let mut state = TransactionState::default();
        let backing = vec![0; TMEMORY_GRANULE_SIZE];
        let mut objects = ObjectTable::default();
        let struct_object = objects
            .allocate_persistent_struct_for_gc_ref(0x701, vec![ObjectValue::I32(7)])
            .unwrap();
        let array_object = objects
            .allocate_persistent_array_for_gc_ref(0x702, vec![ObjectValue::I32(9)])
            .unwrap();

        assert_requires_active(state.acquire_memory_granule_read(0, 0));
        assert_requires_active(state.acquire_memory_granule_write(
            0,
            0,
            vec![0xaa; TMEMORY_GRANULE_SIZE],
        ));
        assert_requires_active(state.acquire_memory_size_read_owned(None, 0));
        assert_requires_active(state.acquire_memory_size_write_owned(None, 0));
        assert_requires_active(state.read_memory_overlay(0, 0, 1, &backing));
        assert_requires_active(state.stage_memory_write(0, 0, &[0xaa], &backing));

        assert_requires_active(state.acquire_global_read_owned(None, 0));
        assert_requires_active(state.acquire_global_write_owned(None, 0));
        assert_requires_active(state.stage_global(0, GlobalSnapshot::I32(11)));

        assert_requires_active(state.acquire_table_granule_read_owned(None, 0, 0, 0));
        assert_requires_active(state.acquire_table_granule_write_owned(None, 0, 0, 0));
        assert_requires_active(state.acquire_table_granule_read_range_owned(None, 0, 0, 1, 0));
        assert_requires_active(state.acquire_table_granule_write_range_owned(None, 0, 0, 1, 0));
        assert_requires_active(state.acquire_table_size_read_owned(None, 0, 0));
        assert_requires_active(state.acquire_table_size_write_owned(None, 0, 0));

        assert_requires_active(state.acquire_object_read(&mut objects, struct_object));
        assert_requires_active(state.acquire_object_write(&mut objects, struct_object));
        assert!(
            state
                .read_struct_field(&mut objects, struct_object, 0)
                .is_err(),
            "persistent object read without an active transaction should not succeed"
        );
        assert!(
            state
                .stage_struct_field(&mut objects, struct_object, 0, ObjectValue::I32(12))
                .is_err(),
            "persistent object write without an active transaction should not succeed"
        );
        assert!(
            state
                .read_array_element(&mut objects, array_object, 0)
                .is_err(),
            "persistent array read without an active transaction should not succeed"
        );
        assert!(
            state
                .stage_array_element(&mut objects, array_object, 0, ObjectValue::I32(12))
                .is_err(),
            "persistent array write without an active transaction should not succeed"
        );
        assert_eq!(current_thread_transaction_for_test(), None);
    }

    #[test]
    fn exported_tfunc_starts_and_clears_transaction_state() {
        clear_current_thread_transaction_for_test();
        let engine = crate::Engine::default();
        let module = transaction_test_module(
            &engine,
            r#"
                (module
                  (import "env" "observe" (tfunc $observe))
                  (tmemory 1)
                  (tfunc (export "first")
                    (tcall $observe)
                    (i32.tstore (i32.const 0) (i32.const 1)))
                  (tfunc (export "second")
                    (tcall $observe)
                    (i32.tstore (i32.const 0) (i32.const 2)))
                  (tfunc (export "read") (result i32)
                    (i32.tload (i32.const 0))))
                "#,
        );
        let mut store = crate::Store::new(&engine, ());
        let observed = Arc::new(Mutex::new(Vec::new()));
        let observe = observing_import(&mut store, Arc::clone(&observed));
        let instance = crate::Instance::new(&mut store, &module, &[observe.into()]).unwrap();
        let first = instance
            .get_typed_func::<(), ()>(&mut store, "first")
            .unwrap();
        let second = instance
            .get_typed_func::<(), ()>(&mut store, "second")
            .unwrap();
        let read = instance
            .get_typed_func::<(), i32>(&mut store, "read")
            .unwrap();

        assert_eq!(current_thread_transaction_for_test(), None);
        first.call(&mut store, ()).unwrap();
        assert_eq!(read.call(&mut store, ()).unwrap(), 1);
        assert_eq!(current_thread_transaction_for_test(), None);

        second.call(&mut store, ()).unwrap();
        assert_eq!(read.call(&mut store, ()).unwrap(), 2);
        assert_eq!(current_thread_transaction_for_test(), None);

        let observed = observed_transaction_ids(&observed);
        assert_eq!(observed.len(), 2);
        assert_active_transaction_id(observed[0]);
        assert_active_transaction_id(observed[1]);
        assert_ne!(observed[0], observed[1]);
    }

    #[test]
    fn trap_path_aborts_and_clears_transaction_state() {
        clear_current_thread_transaction_for_test();
        let engine = crate::Engine::default();
        let module = transaction_test_module(
            &engine,
            r#"
                (module
                  (import "env" "observe" (tfunc $observe))
                  (tmemory 1)
                  (tfunc (export "trap")
                    (tcall $observe)
                    (i32.tstore (i32.const 0) (i32.const 42))
                    (unreachable))
                  (tfunc (export "write")
                    (tcall $observe)
                    (i32.tstore (i32.const 0) (i32.const 7)))
                  (tfunc (export "read") (result i32)
                    (i32.tload (i32.const 0))))
                "#,
        );
        let mut store = crate::Store::new(&engine, ());
        let observed = Arc::new(Mutex::new(Vec::new()));
        let observe = observing_import(&mut store, Arc::clone(&observed));
        let instance = crate::Instance::new(&mut store, &module, &[observe.into()]).unwrap();
        let trap = instance
            .get_typed_func::<(), ()>(&mut store, "trap")
            .unwrap();
        let write = instance
            .get_typed_func::<(), ()>(&mut store, "write")
            .unwrap();
        let read = instance
            .get_typed_func::<(), i32>(&mut store, "read")
            .unwrap();

        assert!(trap.call(&mut store, ()).is_err());
        assert_eq!(current_thread_transaction_for_test(), None);
        assert_eq!(read.call(&mut store, ()).unwrap(), 0);

        write.call(&mut store, ()).unwrap();
        assert_eq!(current_thread_transaction_for_test(), None);
        assert_eq!(read.call(&mut store, ()).unwrap(), 7);

        let observed = observed_transaction_ids(&observed);
        assert_eq!(observed.len(), 2);
        assert_active_transaction_id(observed[0]);
        assert_active_transaction_id(observed[1]);
        assert_ne!(observed[0], observed[1]);
    }

    #[test]
    fn nested_tcall_reuses_active_transaction_until_outer_return() {
        clear_current_thread_transaction_for_test();
        let engine = crate::Engine::default();
        let module = transaction_test_module(
            &engine,
            r#"
                (module
                  (import "env" "observe" (tfunc $observe))
                  (tmemory 1)
                  (tfunc $inner
                    (tcall $observe)
                    (i32.tstore (i32.const 0) (i32.const 1)))
                  (tfunc (export "outer")
                    (tcall $observe)
                    (tcall $inner)
                    (tcall $observe)
                    (i32.tstore (i32.const 0) (i32.const 2)))
                  (tfunc (export "read") (result i32)
                    (i32.tload (i32.const 0))))
                "#,
        );
        let mut store = crate::Store::new(&engine, ());
        let observed = Arc::new(Mutex::new(Vec::new()));
        let observe = observing_import(&mut store, Arc::clone(&observed));
        let instance = crate::Instance::new(&mut store, &module, &[observe.into()]).unwrap();
        let outer = instance
            .get_typed_func::<(), ()>(&mut store, "outer")
            .unwrap();
        let read = instance
            .get_typed_func::<(), i32>(&mut store, "read")
            .unwrap();

        outer.call(&mut store, ()).unwrap();

        assert_eq!(read.call(&mut store, ()).unwrap(), 2);
        assert_eq!(current_thread_transaction_for_test(), None);

        let observed = observed_transaction_ids(&observed);
        assert_eq!(observed.len(), 3);
        assert!(observed.iter().all(Option::is_some));
        assert_eq!(observed[0], observed[1]);
        assert_eq!(observed[1], observed[2]);
    }
}

mod model_object_rebuild {
    use super::*;
    use proptest::prelude::*;
    use proptest::test_runner::{Config, RngSeed, TestCaseError, TestRunner};

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct ModelObjectRecord {
        object_id: u64,
        version: u32,
        kind: u16,
        field: i32,
        committed: bool,
    }

    #[derive(Clone, Copy, Debug)]
    struct ModelObjectSeed {
        object_id: u64,
        field: i32,
        committed: bool,
    }

    #[derive(Debug)]
    struct RecoveredObjectHistory {
        rebuilt: ObjectTable,
        recovered_region: crate::runtime::vm::RecoveredRegion,
        object_winners: Vec<crate::runtime::vm::RecoveredObjectWinner>,
    }

    fn model_kind_strategy() -> impl Strategy<Value = u16> {
        prop_oneof![
            Just(ObjectKind::Struct as u16),
            Just(ObjectKind::Array as u16),
        ]
    }

    fn model_object_history_strategy() -> impl Strategy<Value = Vec<ModelObjectRecord>> {
        prop::collection::vec(model_kind_strategy(), 4).prop_flat_map(|kinds| {
            prop::collection::vec(
                (0u64..=3u64, -20i32..=20i32, any::<bool>()).prop_map(
                    |(object_id, field, committed)| ModelObjectSeed {
                        object_id,
                        field,
                        committed,
                    },
                ),
                1..=8usize,
            )
            .prop_map(move |seeds| {
                let mut versions = BTreeMap::<u64, u32>::new();
                seeds
                    .into_iter()
                    .map(|seed| {
                        let next_version = versions
                            .entry(seed.object_id)
                            .and_modify(|version| *version += 1)
                            .or_insert(1);
                        let kind_index = usize::try_from(seed.object_id).unwrap();
                        ModelObjectRecord {
                            object_id: seed.object_id,
                            version: *next_version,
                            kind: kinds[kind_index],
                            field: seed.field,
                            committed: seed.committed,
                        }
                    })
                    .collect()
            })
        })
    }

    fn model_payload(record: &ModelObjectRecord) -> Result<ObjectPayload> {
        Ok(match object_kind_from_u16(record.kind)? {
            ObjectKind::Struct => ObjectPayload::Struct(vec![ObjectValue::I32(record.field)]),
            ObjectKind::Array => ObjectPayload::Array(vec![ObjectValue::I32(record.field)]),
            kind => bail!("unsupported model object kind for rebuild test: {kind:?}"),
        })
    }

    fn model_domain(record: &ModelObjectRecord) -> Result<crate::runtime::vm::PackedGranuleDomain> {
        Ok(match object_kind_from_u16(record.kind)? {
            ObjectKind::Struct => crate::runtime::vm::PackedGranuleDomain::TStruct,
            ObjectKind::Array => crate::runtime::vm::PackedGranuleDomain::TArray,
            kind => bail!("unsupported model object kind for durable publication: {kind:?}"),
        })
    }

    fn model_type_layout_id(record: &ModelObjectRecord) -> Result<u32> {
        u32::try_from(record.object_id)
            .context("model object id does not fit u32 for type layout id")
            .map(|id| 100 + id)
    }

    fn model_type_layout(record: &ModelObjectRecord) -> Result<PersistentTypeLayout> {
        let id = type_layout::TypeLayoutId::new(model_type_layout_id(record)?)
            .context("model type layout id cannot be zero")?;
        Ok(match object_kind_from_u16(record.kind)? {
            ObjectKind::Struct => PersistentTypeLayout::Struct {
                id,
                fingerprint: 0x5354_5255_4354_1000 | u64::from(id.get()),
                body_size: 4,
                fields: vec![type_layout::StructTraceField {
                    field_index: 0,
                    field_offset: 0,
                    value_size: 4,
                    kind: type_layout::TraceSlotKind::Scalar,
                }],
            },
            ObjectKind::Array => PersistentTypeLayout::Array {
                id,
                fingerprint: 0x4152_5241_5900_1000 | u64::from(id.get()),
                element_size: 4,
                element_kind: type_layout::TraceSlotKind::Scalar,
            },
            kind => bail!("unsupported model object kind for type layout: {kind:?}"),
        })
    }

    fn model_record_bytes(record: &ModelObjectRecord) -> Result<Vec<u8>> {
        encode_object_record_for_test(
            record.object_id,
            record.version,
            model_type_layout_id(record)?,
            &model_payload(record)?,
        )
    }

    fn model_publication(record: &ModelObjectRecord) -> Result<persist::PendingPublication> {
        persist::PendingPublication::persistent_object(
            model_domain(record)?,
            record.object_id,
            record.version,
            model_type_layout_id(record)?,
            model_record_bytes(record)?,
        )
    }

    fn expected_latest_committed_by_object(
        history: &[ModelObjectRecord],
    ) -> BTreeMap<u64, ModelObjectRecord> {
        let mut latest = BTreeMap::<u64, ModelObjectRecord>::new();
        let mut committed_versions = BTreeSet::<(u64, u32)>::new();
        for &record in history {
            if !record.committed {
                continue;
            }
            assert!(
                committed_versions.insert((record.object_id, record.version)),
                "generated model history should not contain duplicate committed object/version pairs"
            );
            match latest.get(&record.object_id).copied() {
                Some(current) if current.version > record.version => {}
                Some(current) if current.version == record.version => unreachable!(),
                _ => {
                    latest.insert(record.object_id, record);
                }
            }
        }
        latest
    }

    fn rebuild_object_table_from_winners(
        recovered_type_layouts: &TypeLayoutRegistry,
        winners: &[crate::runtime::vm::RecoveredObjectWinner],
        source: alloc::sync::Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    ) -> Result<ObjectTable> {
        let mut objects = ObjectTable::default();
        objects.rebuild_from_recovery_with_source_for_test(
            recovered_type_layouts,
            winners,
            source,
        )?;
        Ok(objects)
    }

    fn recover_object_history(history: &[ModelObjectRecord]) -> Result<RecoveredObjectHistory> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("tx-log.bin");
        let mut log = TxDurableLog::create_file_backed(&path, 64)?;

        for record in history {
            log.ensure_type_layout(&model_type_layout(record)?)?;
        }

        for (index, record) in history.iter().enumerate() {
            let stream_id = u32::try_from(
                index
                    .checked_add(1)
                    .context("model object history index overflow while assigning stream id")?,
            )
            .context("model object history stream id does not fit u32")?;
            let txid = stream_id
                .checked_add(400)
                .context("model object history txid overflow")?;
            let publication = model_publication(record)?;
            // This is an arbitrary committed/uncommitted image history model,
            // not a test of frontdoor publication admission.
            let markers = persist::test_support::stage_raw_publications_for_test(
                &mut log,
                stream_id,
                txid,
                &[publication],
            )?;
            if record.committed {
                persist::test_support::commit_raw_publications_for_test(
                    &mut log, stream_id, &markers,
                )?;
            }
        }
        drop(log);

        // This model checks publication reduction and ObjectTable rebuilding,
        // independently of root admission.
        let (recovered_region, object_winners) =
            inspect_file_backed_object_publications_for_test(&path)?;
        let mut rebuilt = ObjectTable::default();
        rebuilt.rebuild_from_recovery_with_source_for_test(
            &recovered_region.type_layouts,
            &object_winners,
            recovered_mapped_source_for_test(&recovered_region),
        )?;

        Ok(RecoveredObjectHistory {
            rebuilt,
            recovered_region,
            object_winners,
        })
    }

    fn recover_rebuilt_object_history(history: &[ModelObjectRecord]) -> Result<ObjectTable> {
        Ok(recover_object_history(history)?.rebuilt)
    }

    fn expected_logical_id(record: &ModelObjectRecord) -> Result<u64> {
        crate::runtime::vm::pack_object_granule_id(model_domain(record)?, record.object_id)
    }

    fn assert_model_object_rebuild_matches_real_recovery(
        history: &[ModelObjectRecord],
    ) -> Result<()> {
        let expected = expected_latest_committed_by_object(history);
        let recovered = recover_object_history(history)?;
        let rebuilt = &recovered.rebuilt;
        let (_, version_floors) = recovered.recovered_region.committed_object_floors()?;
        ensure!(
            version_floors
                == expected
                    .iter()
                    .map(|(&id, record)| (id, record.version))
                    .collect(),
            "committed metadata floors differ from the publication model"
        );
        let recovered_versions = recovered
            .object_winners
            .iter()
            .map(|winner| (winner.object_id, winner.version))
            .collect::<BTreeMap<_, _>>();

        ensure!(
            rebuilt.live_count() == expected.len(),
            "rebuilt object count mismatch\nexpected: {}\nactual:   {}",
            expected.len(),
            rebuilt.live_count()
        );

        for (&object_id, record) in &expected {
            let object = ObjectId {
                object_index: object_id,
            };
            ensure!(
                rebuilt.kind(object)? == object_kind_from_u16(record.kind)?,
                "rebuilt kind mismatch for object {object_id}"
            );
            ensure!(
                rebuilt.is_persistent(object)?,
                "rebuilt object {object_id} should stay persistent"
            );
            ensure!(
                rebuilt.payload(object)? == model_payload(record)?,
                "rebuilt payload mismatch for object {object_id}"
            );
            ensure!(
                rebuilt.pending_publication_for_test(object)?.logical_id
                    == expected_logical_id(record)?,
                "rebuilt logical id mismatch for object {object_id}"
            );
            ensure!(
                rebuilt.pending_publication_for_test(object)?.version == record.version,
                "rebuilt publication version mismatch for object {object_id}"
            );
            ensure!(
                rebuilt.pending_publication_for_test(object)?.type_layout_id
                    == model_type_layout_id(record)?,
                "rebuilt publication type layout mismatch for object {object_id}"
            );
            ensure!(
                rebuilt.trace_object_ids(object)?.is_empty(),
                "model payloads should not carry object references"
            );
            ensure!(
                recovered_versions.get(&object_id) == Some(&record.version),
                "recovered summary version mismatch for object {object_id}"
            );
        }

        for record in history {
            if expected.contains_key(&record.object_id) {
                continue;
            }
            ensure!(
                rebuilt
                    .kind(ObjectId {
                        object_index: record.object_id,
                    })
                    .is_err(),
                "loose-end object {} should not rebuild into a live slot",
                record.object_id
            );
        }

        ensure!(
            recovered.object_winners.len() == expected.len(),
            "recovered object winner count mismatch\nexpected: {}\nactual:   {}",
            expected.len(),
            recovered.object_winners.len()
        );

        Ok(())
    }

    fn corrupt_payload_header_winner(
        source: &crate::runtime::vm::block_region::SyntheticRecoveredWinnerSourceHandle,
    ) -> crate::runtime::vm::RecoveredObjectWinner {
        let payload = ObjectPayload::Array(vec![ObjectValue::I32(9)]);
        let mut record_bytes = encode_object_record_for_test(7, 3, 207, &payload).unwrap();
        record_bytes[20..22].copy_from_slice(&(ObjectKind::Struct as u16).to_le_bytes());

        recovered_object_winner_for_test(source, 7, 3, ObjectKind::Struct as u16, 207, record_bytes)
    }

    #[test]
    fn model_object_rebuild_latest_committed_version_wins() {
        let rebuilt = recover_rebuilt_object_history(&[
            ModelObjectRecord {
                object_id: 41,
                version: 2,
                kind: ObjectKind::Struct as u16,
                field: 20,
                committed: true,
            },
            ModelObjectRecord {
                object_id: 41,
                version: 9,
                kind: ObjectKind::Struct as u16,
                field: 90,
                committed: true,
            },
            ModelObjectRecord {
                object_id: 41,
                version: 7,
                kind: ObjectKind::Struct as u16,
                field: 70,
                committed: true,
            },
        ])
        .unwrap();

        assert_eq!(rebuilt.live_count(), 1);
        assert!(
            rebuilt
                .is_persistent(ObjectId { object_index: 41 })
                .unwrap()
        );
        assert_eq!(
            rebuilt.payload(ObjectId { object_index: 41 }).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(90)])
        );
        assert_eq!(
            rebuilt
                .pending_publication_for_test(ObjectId { object_index: 41 })
                .unwrap()
                .version,
            9
        );
        assert_eq!(
            rebuilt
                .pending_publication_for_test(ObjectId { object_index: 41 })
                .unwrap()
                .type_layout_id,
            141
        );
    }

    #[test]
    fn model_object_rebuild_ignores_loose_end_publication() {
        let rebuilt = recover_rebuilt_object_history(&[
            ModelObjectRecord {
                object_id: 52,
                version: 1,
                kind: ObjectKind::Struct as u16,
                field: 10,
                committed: true,
            },
            ModelObjectRecord {
                object_id: 52,
                version: 3,
                kind: ObjectKind::Struct as u16,
                field: 30,
                committed: false,
            },
        ])
        .unwrap();

        assert_eq!(rebuilt.live_count(), 1);
        assert_eq!(
            rebuilt.payload(ObjectId { object_index: 52 }).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(10)])
        );
    }

    #[test]
    fn model_object_rebuild_preserves_recovered_object_identity() {
        let rebuilt = recover_rebuilt_object_history(&[
            ModelObjectRecord {
                object_id: 77,
                version: 4,
                kind: ObjectKind::Struct as u16,
                field: 17,
                committed: true,
            },
            ModelObjectRecord {
                object_id: 103,
                version: 6,
                kind: ObjectKind::Struct as u16,
                field: 88,
                committed: true,
            },
        ])
        .unwrap();

        let object = ObjectId { object_index: 103 };
        assert_eq!(rebuilt.kind(object).unwrap(), ObjectKind::Struct);
        assert_eq!(
            rebuilt.payload(object).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(88)])
        );
        assert_eq!(
            rebuilt
                .pending_publication_for_test(object)
                .unwrap()
                .logical_id,
            crate::runtime::vm::pack_object_granule_id(
                crate::runtime::vm::PackedGranuleDomain::TStruct,
                103,
            )
            .unwrap()
        );
        assert_eq!(
            rebuilt
                .pending_publication_for_test(object)
                .unwrap()
                .type_layout_id,
            203
        );
    }

    #[test]
    fn model_object_rebuild_rejects_corrupt_payload_header_mismatch() {
        let mut recovered_type_layouts = TypeLayoutRegistry::default();
        recovered_type_layouts
            .insert(PersistentTypeLayout::Struct {
                id: type_layout::TypeLayoutId::new(207).unwrap(),
                fingerprint: 0x5354_5255_4354_0207,
                body_size: 4,
                fields: vec![type_layout::StructTraceField {
                    field_index: 0,
                    field_offset: 0,
                    value_size: 4,
                    kind: type_layout::TraceSlotKind::Scalar,
                }],
            })
            .unwrap();
        let (fixture_source, recovered_source) = synthetic_recovered_mapped_source_for_test();
        let err = rebuild_object_table_from_winners(
            &recovered_type_layouts,
            &[corrupt_payload_header_winner(&fixture_source)],
            recovered_source.clone(),
        )
        .unwrap_err();

        assert!(
            err.to_string()
                .contains("serialized struct payload length is not a multiple of object ABI size")
        );
    }

    #[test]
    fn model_object_mapped_rebuild_rejects_corrupt_payload_header_mismatch() {
        let mut recovered_type_layouts = TypeLayoutRegistry::default();
        recovered_type_layouts
            .insert(PersistentTypeLayout::Struct {
                id: type_layout::TypeLayoutId::new(207).unwrap(),
                fingerprint: 0x5354_5255_4354_0207,
                body_size: 4,
                fields: vec![type_layout::StructTraceField {
                    field_index: 0,
                    field_offset: 0,
                    value_size: 4,
                    kind: type_layout::TraceSlotKind::Scalar,
                }],
            })
            .unwrap();
        let (fixture_source, recovered_source) = synthetic_recovered_mapped_source_for_test();
        let mut objects = ObjectTable::default();
        let err = objects
            .rebuild_from_recovery_with_source_for_test(
                &recovered_type_layouts,
                &[corrupt_payload_header_winner(&fixture_source)],
                recovered_source.clone(),
            )
            .unwrap_err();

        assert!(
            err.to_string()
                .contains("serialized struct payload length is not a multiple of object ABI size")
        );
    }

    #[test]
    fn model_object_rebuild_rejects_duplicate_committed_same_version() {
        let err = recover_object_history(&[
            ModelObjectRecord {
                object_id: 9,
                version: 4,
                kind: ObjectKind::Struct as u16,
                field: 11,
                committed: true,
            },
            ModelObjectRecord {
                object_id: 9,
                version: 4,
                kind: ObjectKind::Struct as u16,
                field: 22,
                committed: true,
            },
        ])
        .unwrap_err();

        assert!(
            err.to_string()
                .contains("duplicate committed object version 4 for object id 9")
        );
    }

    #[test]
    fn model_object_rebuild_generated_histories_match_real_recovery_and_reference_model() {
        let mut runner = TestRunner::new(Config {
            cases: 64,
            failure_persistence: None,
            max_shrink_iters: 256,
            rng_seed: RngSeed::Fixed(0x5eed_0009),
            ..Config::default()
        });

        runner
            .run(&model_object_history_strategy(), |history| {
                assert_model_object_rebuild_matches_real_recovery(&history)
                    .map_err(|error| TestCaseError::fail(error.to_string()))
            })
            .unwrap();
    }
}

mod model_permissions {
    use super::*;
    use proptest::prelude::*;
    use proptest::test_runner::{Config, RngSeed, TestCaseError, TestRunner};

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum PermissionModelOp {
        Begin,
        GrantRead,
        GrantWrite,
        Read,
        Write(i32),
        Downgrade,
        Abort,
        CommitRelease,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum PermissionStepOutcome {
        Bool { ok: bool, value: Option<bool> },
        Read { ok: bool, value: Option<i32> },
        Write { ok: bool },
        Unit { ok: bool },
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct PermissionRuntimeSnapshot {
        active: bool,
        committed_value: i32,
        staged_value: Option<i32>,
        read: bool,
        write: bool,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct PermissionTraceStep {
        outcome: PermissionStepOutcome,
        snapshot: PermissionRuntimeSnapshot,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct PermissionModelState {
        snapshot: PermissionRuntimeSnapshot,
    }

    impl Default for PermissionModelState {
        fn default() -> Self {
            Self {
                snapshot: PermissionRuntimeSnapshot {
                    active: true,
                    committed_value: 7,
                    staged_value: None,
                    read: false,
                    write: false,
                },
            }
        }
    }

    impl PermissionModelState {
        fn apply(&mut self, op: PermissionModelOp) -> PermissionStepOutcome {
            match op {
                PermissionModelOp::Begin => {
                    if self.snapshot.active {
                        return PermissionStepOutcome::Unit { ok: false };
                    }
                    self.snapshot.active = true;
                    self.snapshot.staged_value = None;
                    self.snapshot.read = false;
                    self.snapshot.write = false;
                    PermissionStepOutcome::Unit { ok: true }
                }
                PermissionModelOp::GrantRead => {
                    if !self.snapshot.active {
                        return PermissionStepOutcome::Bool {
                            ok: false,
                            value: None,
                        };
                    }
                    let granted = !self.snapshot.read;
                    self.snapshot.read = true;
                    PermissionStepOutcome::Bool {
                        ok: true,
                        value: Some(granted),
                    }
                }
                PermissionModelOp::GrantWrite => {
                    if !self.snapshot.active {
                        return PermissionStepOutcome::Bool {
                            ok: false,
                            value: None,
                        };
                    }
                    let granted = !self.snapshot.write;
                    self.snapshot.read = true;
                    self.snapshot.write = true;
                    PermissionStepOutcome::Bool {
                        ok: true,
                        value: Some(granted),
                    }
                }
                PermissionModelOp::Read => {
                    if !self.snapshot.active || !self.snapshot.read {
                        return PermissionStepOutcome::Read {
                            ok: false,
                            value: None,
                        };
                    }
                    PermissionStepOutcome::Read {
                        ok: true,
                        value: Some(
                            self.snapshot
                                .staged_value
                                .unwrap_or(self.snapshot.committed_value),
                        ),
                    }
                }
                PermissionModelOp::Write(value) => {
                    if !self.snapshot.active || !self.snapshot.write {
                        return PermissionStepOutcome::Write { ok: false };
                    }
                    self.snapshot.staged_value = Some(value);
                    PermissionStepOutcome::Write { ok: true }
                }
                PermissionModelOp::Downgrade => {
                    if !self.snapshot.active {
                        return PermissionStepOutcome::Bool {
                            ok: false,
                            value: None,
                        };
                    }
                    let removed = self.snapshot.write;
                    self.snapshot.write = false;
                    PermissionStepOutcome::Bool {
                        ok: true,
                        value: Some(removed),
                    }
                }
                PermissionModelOp::Abort => {
                    if !self.snapshot.active {
                        return PermissionStepOutcome::Unit { ok: false };
                    }
                    self.snapshot.active = false;
                    self.snapshot.staged_value = None;
                    self.snapshot.read = false;
                    self.snapshot.write = false;
                    PermissionStepOutcome::Unit { ok: true }
                }
                PermissionModelOp::CommitRelease => {
                    if !self.snapshot.active {
                        return PermissionStepOutcome::Unit { ok: false };
                    }
                    if let Some(value) = self.snapshot.staged_value {
                        self.snapshot.committed_value = value;
                    }
                    self.snapshot.active = false;
                    self.snapshot.staged_value = None;
                    self.snapshot.read = false;
                    self.snapshot.write = false;
                    PermissionStepOutcome::Unit { ok: true }
                }
            }
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct GranulePermissionModelState {
        active: bool,
        read: bool,
        write: bool,
    }

    impl Default for GranulePermissionModelState {
        fn default() -> Self {
            Self {
                active: true,
                read: false,
                write: false,
            }
        }
    }

    fn permission_model_object() -> Result<(ObjectTable, ObjectId)> {
        let mut objects = ObjectTable::default();
        let object =
            objects.allocate_persistent_struct_for_gc_ref(0x611, vec![ObjectValue::I32(7)])?;
        Ok((objects, object))
    }

    fn payload_i32(payload: &ObjectPayload) -> Result<i32> {
        let ObjectPayload::Struct(fields) = payload else {
            bail!("permission model expected struct payload");
        };
        let field = fields
            .first()
            .context("permission model expected one struct field")?;
        let ObjectValue::I32(value) = field else {
            bail!("permission model expected i32 field");
        };
        Ok(*value)
    }

    fn downgrade_granule_write_for_test(
        state: &mut TransactionState,
        granule: GranuleId,
    ) -> Result<bool> {
        let Some(transaction) = state.active else {
            bail!("transaction operation requires an active transaction");
        };
        let removed = state.write_granules.remove(&granule);
        if removed {
            ensure!(
                state.read_granules.contains(&granule),
                "permission downgrade should preserve read permission for {granule:?}"
            );
            if transaction_cc_is_ownerless_multiwriter() {
                #[cfg(not(feature = "transaction-mvcc"))]
                ensure!(
                    state
                        .concurrency
                        .remove_write_version_for_test(transaction, granule),
                    "ownerless permission downgrade expected tx {transaction:?} to have a write version for {granule:?}"
                );
            } else {
                ensure!(
                    state.concurrency.remove_owner_for_granule_for_test(granule)
                        == Some(transaction),
                    "permission downgrade expected tx {transaction:?} to own {granule:?}"
                );
            }
        }
        Ok(removed)
    }

    fn apply_permission_runtime_op(
        state: &mut TransactionState,
        objects: &mut ObjectTable,
        object: ObjectId,
        op: PermissionModelOp,
    ) -> Result<PermissionStepOutcome> {
        match op {
            PermissionModelOp::GrantRead => match state.acquire_object_read(objects, object) {
                Ok(granted) => Ok(PermissionStepOutcome::Bool {
                    ok: true,
                    value: Some(granted),
                }),
                Err(_) => Ok(PermissionStepOutcome::Bool {
                    ok: false,
                    value: None,
                }),
            },
            PermissionModelOp::Begin => match state.begin() {
                Ok(_) => Ok(PermissionStepOutcome::Unit { ok: true }),
                Err(_) => Ok(PermissionStepOutcome::Unit { ok: false }),
            },
            PermissionModelOp::GrantWrite => match state.acquire_object_write(objects, object) {
                Ok(granted) => Ok(PermissionStepOutcome::Bool {
                    ok: true,
                    value: Some(granted),
                }),
                Err(_) => Ok(PermissionStepOutcome::Bool {
                    ok: false,
                    value: None,
                }),
            },
            PermissionModelOp::Read => match state.read_struct_field(objects, object, 0) {
                Ok(ObjectValue::I32(value)) => Ok(PermissionStepOutcome::Read {
                    ok: true,
                    value: Some(value),
                }),
                Ok(other) => bail!("permission model expected i32 field, got {other:?}"),
                Err(_) => Ok(PermissionStepOutcome::Read {
                    ok: false,
                    value: None,
                }),
            },
            PermissionModelOp::Write(value) => {
                match state.stage_struct_field(objects, object, 0, ObjectValue::I32(value)) {
                    Ok(()) => Ok(PermissionStepOutcome::Write { ok: true }),
                    Err(_) => Ok(PermissionStepOutcome::Write { ok: false }),
                }
            }
            PermissionModelOp::Downgrade => {
                let granule = objects.granule_id(object)?;
                match downgrade_granule_write_for_test(state, granule) {
                    Ok(removed) => Ok(PermissionStepOutcome::Bool {
                        ok: true,
                        value: Some(removed),
                    }),
                    Err(_) => Ok(PermissionStepOutcome::Bool {
                        ok: false,
                        value: None,
                    }),
                }
            }
            PermissionModelOp::Abort => match state.abort() {
                Ok(()) => Ok(PermissionStepOutcome::Unit { ok: true }),
                Err(_) => Ok(PermissionStepOutcome::Unit { ok: false }),
            },
            PermissionModelOp::CommitRelease => match state
                .commit_object_payloads(objects)
                .and_then(|_| state.complete_commit())
            {
                Ok(()) => Ok(PermissionStepOutcome::Unit { ok: true }),
                Err(_) => Ok(PermissionStepOutcome::Unit { ok: false }),
            },
        }
    }

    fn permission_runtime_snapshot(
        state: &TransactionState,
        objects: &ObjectTable,
        object: ObjectId,
    ) -> Result<PermissionRuntimeSnapshot> {
        let granule = objects.granule_id(object)?;
        let committed_value = payload_i32(&objects.payload(object)?)?;
        let staged_value = state
            .staged_objects
            .get(&object)
            .map(StagedObjectRecord::payload)
            .map(payload_i32)
            .transpose()?;
        Ok(PermissionRuntimeSnapshot {
            active: state.active.is_some(),
            committed_value,
            staged_value,
            read: state.read_granules.contains(&granule),
            write: state.write_granules.contains(&granule),
        })
    }

    fn run_permission_semantic_schedule(
        schedule: &[PermissionModelOp],
    ) -> Result<Vec<PermissionTraceStep>> {
        let outcome = (|| -> Result<Vec<PermissionTraceStep>> {
            let (mut objects, object) = permission_model_object()?;
            let mut state = TransactionState::new_for_test(TransactionId::from_raw(91));
            let mut model = PermissionModelState::default();
            let mut prefix = Vec::with_capacity(schedule.len());
            let mut trace = Vec::with_capacity(schedule.len());

            let initial = permission_runtime_snapshot(&state, &objects, object)?;
            ensure!(
                initial == model.snapshot,
                "initial permission snapshot diverged\nexpected: {:?}\nactual:   {:?}",
                model.snapshot,
                initial
            );

            for &op in schedule {
                prefix.push(op);
                let expected_outcome = model.apply(op);
                let actual_outcome =
                    apply_permission_runtime_op(&mut state, &mut objects, object, op)?;
                ensure!(
                    actual_outcome == expected_outcome,
                    "permission prefix {prefix:?} produced the wrong outcome\nexpected: {:?}\nactual:   {:?}",
                    expected_outcome,
                    actual_outcome
                );
                let actual_snapshot = permission_runtime_snapshot(&state, &objects, object)?;
                ensure!(
                    actual_snapshot == model.snapshot,
                    "permission prefix {prefix:?} diverged\nexpected: {:?}\nactual:   {:?}",
                    model.snapshot,
                    actual_snapshot
                );
                trace.push(PermissionTraceStep {
                    outcome: actual_outcome,
                    snapshot: actual_snapshot,
                });
            }

            Ok(trace)
        })();
        clear_current_thread_transaction_for_test();
        outcome
    }

    fn granule_permission_snapshot(
        state: &TransactionState,
        granule: GranuleId,
    ) -> GranulePermissionModelState {
        GranulePermissionModelState {
            active: state.active.is_some(),
            read: state.read_granules.contains(&granule),
            write: state.write_granules.contains(&granule),
        }
    }

    fn assert_generic_granule_reacquires_after_abort(granule: GranuleId) {
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(101));
        assert!(state.acquire_granule_write(granule, 0).unwrap());
        assert_eq!(
            granule_permission_snapshot(&state, granule),
            GranulePermissionModelState {
                active: true,
                read: true,
                write: true,
            }
        );
        state.abort().unwrap();
        assert_eq!(
            granule_permission_snapshot(&state, granule),
            GranulePermissionModelState {
                active: false,
                read: false,
                write: false,
            }
        );
        state.begin().unwrap();
        assert!(state.acquire_granule_write(granule, 1).unwrap());
        state.abort().unwrap();
        clear_current_thread_transaction_for_test();
    }

    fn assert_generic_granule_reacquires_after_commit(granule: GranuleId) {
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(102));
        assert!(state.acquire_granule_read(granule, 0).unwrap());
        assert!(state.acquire_granule_write(granule, 0).unwrap());
        state.complete_commit().unwrap();
        assert_eq!(
            granule_permission_snapshot(&state, granule),
            GranulePermissionModelState {
                active: false,
                read: false,
                write: false,
            }
        );
        state.begin().unwrap();
        assert!(state.acquire_granule_read(granule, 1).unwrap());
        assert!(state.acquire_granule_write(granule, 1).unwrap());
        state.abort().unwrap();
        clear_current_thread_transaction_for_test();
    }

    #[test]
    fn model_permissions_write_without_permission_fails_without_mutating_state() {
        let trace = run_permission_semantic_schedule(&[PermissionModelOp::Write(9)]).unwrap();

        assert_eq!(trace.len(), 1);
        assert_eq!(trace[0].snapshot, PermissionModelState::default().snapshot);
        assert_eq!(trace[0].outcome, PermissionStepOutcome::Write { ok: false });
    }

    #[test]
    fn model_permissions_read_permission_allows_read_without_write() {
        let trace = run_permission_semantic_schedule(&[
            PermissionModelOp::GrantRead,
            PermissionModelOp::Read,
            PermissionModelOp::Write(9),
        ])
        .unwrap();

        assert_eq!(trace[2].outcome, PermissionStepOutcome::Write { ok: false });
        assert_eq!(
            trace[0].outcome,
            PermissionStepOutcome::Bool {
                ok: true,
                value: Some(true),
            }
        );
        assert_eq!(
            trace[1].outcome,
            PermissionStepOutcome::Read {
                ok: true,
                value: Some(7),
            }
        );
        assert_eq!(
            trace[2].snapshot,
            PermissionRuntimeSnapshot {
                active: true,
                committed_value: 7,
                staged_value: None,
                read: true,
                write: false,
            }
        );
    }

    #[test]
    fn model_permissions_write_permission_grants_staged_mutation_and_reads_staged_value() {
        let trace = run_permission_semantic_schedule(&[
            PermissionModelOp::GrantWrite,
            PermissionModelOp::Write(9),
            PermissionModelOp::Read,
        ])
        .unwrap();

        assert_eq!(
            trace[0].outcome,
            PermissionStepOutcome::Bool {
                ok: true,
                value: Some(true),
            }
        );
        assert_eq!(trace[1].outcome, PermissionStepOutcome::Write { ok: true });
        assert_eq!(
            trace[2].outcome,
            PermissionStepOutcome::Read {
                ok: true,
                value: Some(9),
            }
        );
        assert_eq!(
            trace[2].snapshot,
            PermissionRuntimeSnapshot {
                active: true,
                committed_value: 7,
                staged_value: Some(9),
                read: true,
                write: true,
            }
        );
    }

    #[test]
    fn model_permissions_downgrade_rejects_future_writes_until_reacquired() {
        let trace = run_permission_semantic_schedule(&[
            PermissionModelOp::GrantWrite,
            PermissionModelOp::Write(9),
            PermissionModelOp::Downgrade,
            PermissionModelOp::Read,
            PermissionModelOp::Write(10),
            PermissionModelOp::GrantWrite,
            PermissionModelOp::Write(10),
            PermissionModelOp::Read,
        ])
        .unwrap();

        assert_eq!(trace[4].outcome, PermissionStepOutcome::Write { ok: false });
        assert_eq!(
            trace[2].outcome,
            PermissionStepOutcome::Bool {
                ok: true,
                value: Some(true),
            }
        );
        assert_eq!(
            trace[3].outcome,
            PermissionStepOutcome::Read {
                ok: true,
                value: Some(9),
            }
        );
        assert_eq!(
            trace[5].outcome,
            PermissionStepOutcome::Bool {
                ok: true,
                value: Some(true),
            }
        );
        assert_eq!(
            trace[7].outcome,
            PermissionStepOutcome::Read {
                ok: true,
                value: Some(10),
            }
        );
    }

    #[test]
    fn model_permissions_abort_discards_state() {
        let trace = run_permission_semantic_schedule(&[
            PermissionModelOp::GrantWrite,
            PermissionModelOp::Write(9),
            PermissionModelOp::Abort,
            PermissionModelOp::Read,
            PermissionModelOp::Begin,
            PermissionModelOp::GrantRead,
            PermissionModelOp::Read,
            PermissionModelOp::GrantWrite,
            PermissionModelOp::Write(10),
            PermissionModelOp::Read,
        ])
        .unwrap();

        assert_eq!(
            trace[3].outcome,
            PermissionStepOutcome::Read {
                ok: false,
                value: None,
            }
        );
        assert_eq!(trace[2].outcome, PermissionStepOutcome::Unit { ok: true });
        assert_eq!(trace[4].outcome, PermissionStepOutcome::Unit { ok: true });
        assert_eq!(
            trace[5].outcome,
            PermissionStepOutcome::Bool {
                ok: true,
                value: Some(true),
            }
        );
        assert_eq!(
            trace[6].outcome,
            PermissionStepOutcome::Read {
                ok: true,
                value: Some(7),
            }
        );
        assert_eq!(
            trace[7].outcome,
            PermissionStepOutcome::Bool {
                ok: true,
                value: Some(true),
            }
        );
        assert_eq!(
            trace[9].outcome,
            PermissionStepOutcome::Read {
                ok: true,
                value: Some(10),
            }
        );
        assert_eq!(
            trace[3].snapshot,
            PermissionRuntimeSnapshot {
                active: false,
                committed_value: 7,
                staged_value: None,
                read: false,
                write: false,
            }
        );
    }

    #[test]
    fn model_permissions_commit_release_clears_permissions_and_commits_value() {
        let trace = run_permission_semantic_schedule(&[
            PermissionModelOp::GrantWrite,
            PermissionModelOp::Write(9),
            PermissionModelOp::CommitRelease,
            PermissionModelOp::Read,
            PermissionModelOp::Begin,
            PermissionModelOp::GrantRead,
            PermissionModelOp::Read,
            PermissionModelOp::GrantWrite,
            PermissionModelOp::Write(10),
            PermissionModelOp::Read,
        ])
        .unwrap();

        assert_eq!(
            trace[3].outcome,
            PermissionStepOutcome::Read {
                ok: false,
                value: None,
            }
        );
        assert_eq!(trace[2].outcome, PermissionStepOutcome::Unit { ok: true });
        assert_eq!(trace[4].outcome, PermissionStepOutcome::Unit { ok: true });
        assert_eq!(
            trace[5].outcome,
            PermissionStepOutcome::Bool {
                ok: true,
                value: Some(true),
            }
        );
        assert_eq!(
            trace[6].outcome,
            PermissionStepOutcome::Read {
                ok: true,
                value: Some(9),
            }
        );
        assert_eq!(
            trace[7].outcome,
            PermissionStepOutcome::Bool {
                ok: true,
                value: Some(true),
            }
        );
        assert_eq!(
            trace[9].outcome,
            PermissionStepOutcome::Read {
                ok: true,
                value: Some(10),
            }
        );
        assert_eq!(
            trace[3].snapshot,
            PermissionRuntimeSnapshot {
                active: false,
                committed_value: 9,
                staged_value: None,
                read: false,
                write: false,
            }
        );
    }

    #[test]
    fn model_permissions_generic_granule_state_is_not_object_specific() {
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(92));
        let granule = GranuleId::TGlobal {
            volatile_owner: None,
            instance: Some(4),
            global_index: 1,
        };

        assert_eq!(
            granule_permission_snapshot(&state, granule),
            GranulePermissionModelState::default()
        );

        assert!(state.acquire_granule_read(granule, 0).unwrap());
        assert_eq!(
            granule_permission_snapshot(&state, granule),
            GranulePermissionModelState {
                active: true,
                read: true,
                write: false,
            }
        );

        assert!(state.acquire_granule_write(granule, 0).unwrap());
        assert_eq!(
            granule_permission_snapshot(&state, granule),
            GranulePermissionModelState {
                active: true,
                read: true,
                write: true,
            }
        );

        state.complete_commit().unwrap();
        assert_eq!(
            granule_permission_snapshot(&state, granule),
            GranulePermissionModelState {
                active: false,
                read: false,
                write: false,
            }
        );
        clear_current_thread_transaction_for_test();
    }

    #[test]
    fn model_permissions_ttable_granule_reacquires_after_abort() {
        assert_generic_granule_reacquires_after_abort(GranuleId::TTable {
            instance: Some(3),
            table_index: 2,
            granule_index: 1,
        });
    }

    #[test]
    fn model_permissions_ttable_size_reacquires_after_commit() {
        assert_generic_granule_reacquires_after_commit(GranuleId::TTableSize {
            instance: Some(3),
            table_index: 2,
        });
    }

    #[test]
    fn model_permissions_tglobal_reacquires_after_commit() {
        assert_generic_granule_reacquires_after_commit(GranuleId::TGlobal {
            volatile_owner: None,
            instance: Some(3),
            global_index: 4,
        });
    }

    fn permission_model_op_strategy() -> impl Strategy<Value = PermissionModelOp> {
        prop_oneof![
            Just(PermissionModelOp::Begin),
            Just(PermissionModelOp::GrantRead),
            Just(PermissionModelOp::GrantWrite),
            Just(PermissionModelOp::Read),
            (0i32..=15).prop_map(PermissionModelOp::Write),
            Just(PermissionModelOp::Downgrade),
            Just(PermissionModelOp::Abort),
            Just(PermissionModelOp::CommitRelease),
        ]
    }

    #[test]
    fn model_permissions_generated_short_sequences_match_reference_world() {
        let mut runner = TestRunner::new(Config {
            cases: 64,
            failure_persistence: None,
            max_shrink_iters: 256,
            rng_seed: RngSeed::Fixed(0x5eed_0006),
            ..Config::default()
        });

        runner
            .run(
                &prop::collection::vec(permission_model_op_strategy(), 1..=10usize),
                |schedule| {
                    run_permission_semantic_schedule(&schedule)
                        .map_err(|error| TestCaseError::fail(error.to_string()))?;
                    Ok(())
                },
            )
            .unwrap();
    }
}

#[test]
fn transaction_object_tstruct_field_helpers_read_staged_payload_before_committed_record() {
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_struct(vec![ObjectValue::I32(1), ObjectValue::I64(2)])
        .unwrap();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();

    assert_eq!(
        state.read_struct_field(&mut objects, object, 0).unwrap(),
        ObjectValue::I32(1)
    );
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(9))
        .unwrap();

    assert_eq!(objects.version(object).unwrap(), 1);
    assert_eq!(
        objects.payload(object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(1), ObjectValue::I64(2)])
    );
    assert_eq!(
        state.read_struct_field(&mut objects, object, 0).unwrap(),
        ObjectValue::I32(9)
    );
    assert!(state.owns_granule_write(objects.granule_id(object).unwrap()));

    assert!(state.commit_object_payloads(&mut objects).unwrap());
    state.complete_commit().unwrap();

    assert_eq!(
        objects.payload(object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(9), ObjectValue::I64(2)])
    );
    assert!(!state.owns_granule_write(objects.granule_id(object).unwrap()));
}

#[test]
fn transaction_object_tstruct_field_abort_discards_staged_payload() {
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_struct(vec![ObjectValue::I32(1), ObjectValue::I32(2)])
        .unwrap();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_struct_field(&mut objects, object, 1, ObjectValue::I32(7))
        .unwrap();
    assert_eq!(
        state.read_struct_field(&mut objects, object, 1).unwrap(),
        ObjectValue::I32(7)
    );

    state.abort().unwrap();

    assert_eq!(
        objects.payload(object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(1), ObjectValue::I32(2)])
    );
    assert!(!state.owns_object_write(object));
}

#[test]
fn transaction_object_abort_frees_objects_allocated_by_active_transaction() {
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    let object = objects.allocate_struct(vec![ObjectValue::I32(1)]).unwrap();
    state.record_allocated_object(object).unwrap();
    assert_eq!(objects.live_count(), 1);

    state.abort_allocated_objects(&mut objects).unwrap();

    assert!(state.active_transaction().is_none());
    assert_eq!(objects.live_count(), 0);
    assert!(objects.kind(object).is_err());

    let reused = objects.allocate_array(vec![ObjectValue::I32(2)]).unwrap();
    assert_eq!(reused, object);
}

#[test]
fn transaction_object_commit_keeps_objects_allocated_by_active_transaction() {
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    let object = objects.allocate_struct(vec![ObjectValue::I32(1)]).unwrap();
    state.record_allocated_object(object).unwrap();
    state.complete_commit().unwrap();

    assert_eq!(objects.live_count(), 1);
    assert_eq!(
        objects.payload(object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(1)])
    );

    state.begin().unwrap();
    state.abort_allocated_objects(&mut objects).unwrap();

    assert_eq!(objects.live_count(), 1);
    assert_eq!(
        objects.payload(object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(1)])
    );
}

#[test]
fn transaction_local_object_allocation_is_isolated_until_commit() {
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    let local = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(1)], None)
        .unwrap();
    let handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, local, |_| false)
        .unwrap();

    assert!(local.object_index >= (1u64 << 63));
    assert_eq!(objects.live_count(), 0);
    assert!(objects.kind(local).is_err());
    assert_eq!(
        state.known_object_id_for_transaction_ref_handle(&objects, handle),
        Some(local)
    );
    assert!(
        objects
            .known_object_id_for_transaction_ref_handle(native_volatile_handle_for_test(handle))
            .is_none()
    );

    state
        .stage_struct_field(&mut objects, local, 0, ObjectValue::I32(9))
        .unwrap();
    assert_eq!(
        state.read_struct_field(&mut objects, local, 0).unwrap(),
        ObjectValue::I32(9)
    );
    assert_eq!(objects.live_count(), 0);

    assert!(!state.commit_object_payloads(&mut objects).unwrap());
    assert_eq!(objects.live_count(), 0);
    assert!(
        objects
            .known_object_id_for_transaction_ref_handle(native_volatile_handle_for_test(handle))
            .is_none()
    );
    assert_eq!(
        state.known_object_id_for_transaction_ref_handle(&objects, handle),
        None
    );

    state.complete_commit().unwrap();
}

#[test]
fn transaction_local_commit_persists_only_root_reachable_graph() {
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    let child = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(7)], None)
        .unwrap();
    let root = state
        .allocate_transaction_local_struct(
            vec![ObjectValue::Ref(Some(child)), ObjectValue::Ref(Some(child))],
            None,
        )
        .unwrap();
    let unreachable = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(99)], None)
        .unwrap();
    let child_handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, child, |_| false)
        .unwrap();
    let root_handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, root, |_| false)
        .unwrap();
    let unreachable_handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, unreachable, |_| false)
        .unwrap();

    state
        .stage_global_owned(None, 0, GlobalSnapshot::TxnRef(root_handle))
        .unwrap();

    assert!(
        state
            .promote_persistent_references_before_commit(&mut objects)
            .unwrap()
    );
    assert!(state.commit_object_payloads(&mut objects).unwrap());

    let promoted_child = objects
        .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(child_handle))
        .unwrap();
    let promoted_root = objects
        .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(root_handle))
        .unwrap();
    assert!(objects.is_persistent(promoted_child).unwrap());
    assert!(objects.is_persistent(promoted_root).unwrap());
    assert_eq!(objects.live_count(), 2);
    assert_eq!(
        objects.payload(promoted_child).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(7)])
    );
    assert_eq!(
        objects.payload(promoted_root).unwrap(),
        ObjectPayload::Struct(vec![
            ObjectValue::Ref(Some(promoted_child)),
            ObjectValue::Ref(Some(promoted_child)),
        ])
    );
    assert_eq!(
        state.known_object_id_for_transaction_ref_handle(&objects, child_handle),
        Some(promoted_child)
    );
    assert_eq!(
        state.known_object_id_for_transaction_ref_handle(&objects, root_handle),
        Some(promoted_root)
    );
    assert_eq!(
        state.known_object_id_for_transaction_ref_handle(&objects, unreachable_handle),
        None
    );
    assert!(
        objects
            .known_object_id_for_transaction_ref_handle(native_volatile_handle_for_test(
                unreachable_handle
            ))
            .is_none()
    );

    let root_delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    assert_eq!(
        root_delta
            .roots
            .get(&PersistentRootKey::Global {
                instance: None,
                global_index: 0,
            })
            .cloned()
            .unwrap(),
        object_set([promoted_root])
    );
    state
        .complete_commit_with_persistent_root_delta_for_test(root_delta)
        .unwrap();
}

#[test]
fn transaction_local_object_promotion_rebinds_handle_to_promoted_object() {
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    let local = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(7)], None)
        .unwrap();
    let handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, local, |_| false)
        .unwrap();
    state
        .stage_global_owned(None, 0, GlobalSnapshot::TxnRef(handle))
        .unwrap();

    let promoted = state
        .promote_transaction_object_graph_for_test(&mut objects, local)
        .unwrap();
    let mut publications = Vec::new();
    assert!(
        state
            .commit_object_payloads_into(&mut objects, &mut publications)
            .unwrap()
    );
    assert_eq!(
        objects
            .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(handle))
            .unwrap(),
        promoted
    );
    assert_eq!(
        state.known_object_id_for_transaction_ref_handle(&objects, handle),
        Some(promoted)
    );
    assert_eq!(objects.runtime_type_index(promoted).unwrap(), None);

    let root_delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    assert!(
        root_delta
            .roots
            .values()
            .any(|roots| roots.contains(&promoted))
    );
    state
        .complete_commit_with_persistent_root_delta_for_test(root_delta)
        .unwrap();
}

#[test]
fn transaction_local_struct_commit_preserves_runtime_type_and_rebinds_handle() {
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();
    let runtime_type_index = wasmtime_environ::VMSharedTypeIndex::new(0x7a1);

    state.begin().unwrap();
    let local = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(7)], Some(runtime_type_index))
        .unwrap();
    let handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, local, |_| false)
        .unwrap();
    state
        .stage_global_owned(None, 0, GlobalSnapshot::TxnRef(handle))
        .unwrap();

    assert!(
        state
            .promote_persistent_references_before_commit(&mut objects)
            .unwrap()
    );
    let promoted = state.promoted_object_for_test(local).unwrap();
    assert!(state.commit_object_payloads(&mut objects).unwrap());

    let root_delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    state
        .complete_commit_with_persistent_root_delta_for_test(root_delta)
        .unwrap();

    assert_eq!(
        objects
            .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(handle))
            .unwrap(),
        promoted
    );
    assert_eq!(
        state.known_object_id_for_transaction_ref_handle(&objects, handle),
        Some(promoted)
    );
    assert_eq!(
        objects.runtime_type_index(promoted).unwrap(),
        Some(runtime_type_index)
    );
}

#[test]
fn transaction_local_array_commit_preserves_runtime_type_and_rebinds_handle() {
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();
    let runtime_type_index = wasmtime_environ::VMSharedTypeIndex::new(0x7a2);

    state.begin().unwrap();
    let local = state
        .allocate_transaction_local_array(
            vec![ObjectValue::I32(9), ObjectValue::I32(11)],
            Some(runtime_type_index),
        )
        .unwrap();
    let handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, local, |_| false)
        .unwrap();
    state
        .stage_global_owned(None, 0, GlobalSnapshot::TxnRef(handle))
        .unwrap();

    assert!(
        state
            .promote_persistent_references_before_commit(&mut objects)
            .unwrap()
    );
    let promoted = state.promoted_object_for_test(local).unwrap();
    assert!(state.commit_object_payloads(&mut objects).unwrap());

    let root_delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    state
        .complete_commit_with_persistent_root_delta_for_test(root_delta)
        .unwrap();

    assert_eq!(
        objects
            .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(handle))
            .unwrap(),
        promoted
    );
    assert_eq!(
        state.known_object_id_for_transaction_ref_handle(&objects, handle),
        Some(promoted)
    );
    assert_eq!(
        objects.runtime_type_index(promoted).unwrap(),
        Some(runtime_type_index)
    );
}

#[test]
fn transaction_escape_retention_preserves_only_live_cyclic_array_graphs() {
    for abort in [false, true] {
        let mut objects = ObjectTable::default();
        let mut state = TransactionState::default();
        state.begin().unwrap();
        let parent = state
            .allocate_transaction_local_struct(
                vec![ObjectValue::Ref(None), ObjectValue::Ref(None)],
                None,
            )
            .unwrap();
        let array = state
            .allocate_transaction_local_array(
                vec![
                    ObjectValue::Ref(Some(parent)),
                    ObjectValue::Ref(Some(parent)),
                ],
                None,
            )
            .unwrap();
        state
            .stage_struct_field(&mut objects, parent, 0, ObjectValue::Ref(Some(array)))
            .unwrap();
        state
            .stage_struct_field(&mut objects, parent, 1, ObjectValue::Ref(Some(array)))
            .unwrap();
        let garbage = state
            .allocate_transaction_local_struct(vec![ObjectValue::I32(999)], None)
            .unwrap();
        let parent_handle = state
            .transaction_ref_handle_for_object_id_avoiding(&mut objects, parent, |_| false)
            .unwrap();
        let array_handle = state
            .transaction_ref_handle_for_object_id_avoiding(&mut objects, array, |_| false)
            .unwrap();
        let garbage_handle = state
            .transaction_ref_handle_for_object_id_avoiding(&mut objects, garbage, |_| false)
            .unwrap();
        state.preserve_transaction_object(parent).unwrap();
        state.preserve_transaction_object(array).unwrap();
        state
            .finalize_transaction_local_objects_after_promotion(&mut objects)
            .unwrap();
        assert_eq!(objects.live_count(), 2);
        assert!(
            objects
                .known_object_id_for_transaction_ref_handle(native_volatile_handle_for_test(
                    garbage_handle
                ))
                .is_none()
        );
        let retained_parent = objects
            .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(parent_handle))
            .unwrap();
        let retained_array = objects
            .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(array_handle))
            .unwrap();
        assert!(
            objects
                .is_workspace_shared_volatile(retained_parent)
                .unwrap()
        );
        assert!(
            objects
                .is_workspace_shared_volatile(retained_array)
                .unwrap()
        );
        if abort {
            state.abort_allocated_objects(&mut objects).unwrap();
            assert_eq!(objects.live_count(), 0);
            assert!(
                objects
                    .known_object_id_for_transaction_ref_handle(native_volatile_handle_for_test(
                        parent_handle
                    ))
                    .is_none()
            );
            assert!(
                objects
                    .known_object_id_for_transaction_ref_handle(native_volatile_handle_for_test(
                        array_handle
                    ))
                    .is_none()
            );
            continue;
        }
        let mut publications = Vec::new();
        state
            .commit_object_payloads_into(&mut objects, &mut publications)
            .unwrap();
        assert!(publications.is_empty());
        state.complete_commit().unwrap();
        assert_eq!(
            objects.payload(retained_parent).unwrap(),
            ObjectPayload::Struct(vec![
                ObjectValue::Ref(Some(retained_array)),
                ObjectValue::Ref(Some(retained_array))
            ])
        );
        assert_eq!(
            objects.payload(retained_array).unwrap(),
            ObjectPayload::Array(vec![
                ObjectValue::Ref(Some(retained_parent)),
                ObjectValue::Ref(Some(retained_parent))
            ])
        );
        state.begin().unwrap();
        state
            .stage_global_owned(None, 0, GlobalSnapshot::TxnRef(parent_handle))
            .unwrap();
        state
            .promote_persistent_references_before_commit(&mut objects)
            .unwrap();
        state.commit_object_payloads(&mut objects).unwrap();
        let roots = state
            .staged_persistent_root_delta_for_test(&objects)
            .unwrap();
        state
            .complete_commit_with_persistent_root_delta_for_test(roots)
            .unwrap();
        assert_eq!(objects.live_count(), 2);
        assert!(objects.is_persistent(retained_parent).unwrap());
        assert!(objects.is_persistent(retained_array).unwrap());
        assert_eq!(
            objects
                .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(
                    parent_handle
                ))
                .unwrap(),
            retained_parent
        );
        assert_eq!(
            objects
                .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(array_handle))
                .unwrap(),
            retained_array
        );
    }
}

#[test]
fn transaction_local_object_promotion_preserves_cycles() {
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();

    state.begin().unwrap();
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
        .stage_global_owned(None, 0, GlobalSnapshot::TxnRef(left_handle))
        .unwrap();

    assert!(
        state
            .promote_persistent_references_before_commit(&mut objects)
            .unwrap()
    );
    assert!(state.commit_object_payloads(&mut objects).unwrap());

    let promoted_left = objects
        .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(left_handle))
        .unwrap();
    let promoted_right = objects
        .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(right_handle))
        .unwrap();
    assert_eq!(objects.live_count(), 2);
    assert_eq!(
        objects.payload(promoted_left).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::Ref(Some(promoted_right))])
    );
    assert_eq!(
        objects.payload(promoted_right).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::Ref(Some(promoted_left))])
    );

    let root_delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    assert_eq!(
        root_delta
            .roots
            .get(&PersistentRootKey::Global {
                instance: None,
                global_index: 0,
            })
            .cloned()
            .unwrap(),
        object_set([promoted_left])
    );
    state
        .complete_commit_with_persistent_root_delta_for_test(root_delta)
        .unwrap();
}

#[test]
fn transaction_local_objects_materialize_across_workspace_switches() {
    clear_current_thread_transaction_for_test();
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();
    let outer = TransactionId::from_raw(31);
    let target = TransactionId::from_raw(32);
    let argument_type = wasmtime_environ::VMSharedTypeIndex::new(0x7b1);
    let result_type = wasmtime_environ::VMSharedTypeIndex::new(0x7b2);

    state.enter_transaction(outer).unwrap();
    let argument = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(41)], Some(argument_type))
        .unwrap();
    let argument_handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, argument, |_| false)
        .unwrap();
    state
        .materialize_transaction_local_objects_for_workspace_switch(&mut objects)
        .unwrap();
    let shared_argument = objects
        .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(argument_handle))
        .unwrap();
    assert!(!objects.is_persistent(shared_argument).unwrap());
    assert_eq!(
        objects.runtime_type_index(shared_argument).unwrap(),
        Some(argument_type)
    );

    state.enter_transaction(target).unwrap();
    assert!(
        state
            .acquire_tref_read_for_transaction_ref_handle(&mut objects, argument_handle)
            .unwrap()
    );
    assert_eq!(
        state
            .read_struct_field(&mut objects, shared_argument, 0)
            .unwrap(),
        ObjectValue::I32(41)
    );

    let result = state
        .allocate_transaction_local_struct(vec![ObjectValue::I64(99)], Some(result_type))
        .unwrap();
    let result_handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, result, |_| false)
        .unwrap();
    state
        .materialize_transaction_local_objects_for_workspace_switch(&mut objects)
        .unwrap();
    state.restore_transaction(Some(outer)).unwrap();

    let shared_result = state
        .object_id_for_transaction_ref_handle(&objects, result_handle)
        .unwrap();
    assert!(!objects.is_persistent(shared_result).unwrap());
    assert_eq!(
        state.runtime_type_index(&objects, shared_result).unwrap(),
        Some(result_type)
    );
    assert!(
        state
            .acquire_tref_read_for_transaction_ref_handle(&mut objects, result_handle)
            .unwrap()
    );
    assert_eq!(
        state
            .read_struct_field(&mut objects, shared_result, 0)
            .unwrap(),
        ObjectValue::I64(99)
    );

    state.abort().unwrap();
    state.restore_transaction(Some(target)).unwrap();
    state.abort().unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn transaction_materialized_promotion_preserves_shared_graph_identity() {
    clear_current_thread_transaction_for_test();
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();
    let owner = TransactionId::from_raw(41);
    let observer = TransactionId::from_raw(42);

    state.enter_transaction(owner).unwrap();
    let local = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(9)], None)
        .unwrap();
    let handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, local, |_| false)
        .unwrap();
    state
        .materialize_transaction_local_objects_for_workspace_switch(&mut objects)
        .unwrap();
    let volatile = objects
        .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(handle))
        .unwrap();
    assert!(!objects.is_persistent(volatile).unwrap());

    state.restore_transaction(None).unwrap();
    state.enter_transaction(observer).unwrap();
    let container = state
        .allocate_transaction_local_struct(vec![ObjectValue::Ref(Some(volatile))], None)
        .unwrap();
    let container_handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, container, |_| false)
        .unwrap();
    state
        .materialize_transaction_local_objects_for_workspace_switch(&mut objects)
        .unwrap();
    let shared_container = objects
        .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(container_handle))
        .unwrap();
    state.restore_transaction(None).unwrap();

    state.restore_transaction(Some(owner)).unwrap();
    state
        .stage_global_owned(None, 0, GlobalSnapshot::TxnRef(handle))
        .unwrap();
    assert!(
        state
            .promote_persistent_references_before_commit(&mut objects)
            .unwrap()
    );
    let persistent = state.promoted_object_for_test(volatile).unwrap();
    assert_eq!(persistent, volatile);
    assert!(state.commit_object_payloads(&mut objects).unwrap());

    assert_eq!(
        objects
            .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(handle))
            .unwrap(),
        persistent,
        "the original raw handle must retain the promoted object's identity"
    );
    assert!(objects.is_persistent(volatile).unwrap());
    assert_eq!(objects.live_count(), 2);
    let root_delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    state
        .complete_commit_with_persistent_root_delta_for_test(root_delta)
        .unwrap();

    state.restore_transaction(Some(observer)).unwrap();
    assert!(
        state
            .acquire_tref_read_for_transaction_ref_handle(&mut objects, container_handle)
            .unwrap()
    );
    assert_eq!(
        state
            .read_struct_field(&mut objects, shared_container, 0)
            .unwrap(),
        ObjectValue::Ref(Some(volatile)),
        "an escaped C -> X edge must retain X's one identity across publication"
    );
    assert!(
        state
            .acquire_tref_write_for_transaction_ref_handle(&mut objects, handle)
            .unwrap()
    );
    state
        .stage_struct_field(&mut objects, volatile, 0, ObjectValue::I32(17))
        .unwrap();
    assert!(state.commit_object_payloads(&mut objects).unwrap());
    state.complete_commit().unwrap();
    assert_eq!(
        objects.payload(volatile).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(17)])
    );
    assert_eq!(objects.live_count(), 2);
    clear_current_thread_transaction_for_test();
}

#[test]
fn transaction_materialized_promotion_publication_failure_keeps_volatile_identity() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::default();
    let mut objects = ObjectTable::default();
    objects.set_shared_region_runtime(Some(runtime.clone()));
    let mut state = TransactionState::default();
    state.set_shared_region_runtime(Some(runtime.clone()));

    state
        .enter_transaction(TransactionId::from_raw(43))
        .unwrap();
    let local = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(5)], None)
        .unwrap();
    let handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, local, |_| false)
        .unwrap();
    state
        .materialize_transaction_local_objects_for_workspace_switch(&mut objects)
        .unwrap();
    let volatile = objects
        .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(handle))
        .unwrap();
    state
        .stage_global_owned(None, 0, GlobalSnapshot::TxnRef(handle))
        .unwrap();
    state
        .promote_persistent_references_before_commit(&mut objects)
        .unwrap();

    let error = state
        .commit_object_payloads_with(&mut objects, None, |_| {
            bail!("injected persistent publication failure")
        })
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("injected persistent publication failure")
    );
    assert!(!objects.is_persistent(volatile).unwrap());
    assert_eq!(
        objects
            .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(handle))
            .unwrap(),
        volatile
    );
    assert!(
        runtime
            .persistent_object_directory_entry(volatile)
            .unwrap()
            .is_none(),
        "failed publication must not install durable object metadata"
    );

    state.abort_allocated_objects(&mut objects).unwrap();
    state.begin_with_region_runtime(&runtime).unwrap();
    assert!(
        state
            .acquire_tref_read_for_transaction_ref_handle(&mut objects, handle)
            .unwrap()
    );
    assert_eq!(
        state.read_struct_field(&mut objects, volatile, 0).unwrap(),
        ObjectValue::I32(5)
    );
    state.abort().unwrap();
    clear_current_thread_transaction_for_test();
}

fn assert_local_permission_survives_materialization(write: bool) {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::default();
    let mut objects = ObjectTable::default();
    objects.set_shared_region_runtime(Some(runtime.clone()));
    let mut state = TransactionState::default();
    state.set_shared_region_runtime(Some(runtime));
    let owner = TransactionId::from_raw(1);
    let contender = TransactionId::from_raw(100_001);

    state.enter_transaction(owner).unwrap();
    let local = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(1)], None)
        .unwrap();
    let handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, local, |_| false)
        .unwrap();
    if write {
        state
            .acquire_tref_write_for_transaction_ref_handle(&mut objects, handle)
            .unwrap();
    } else {
        state
            .acquire_tref_read_for_transaction_ref_handle(&mut objects, handle)
            .unwrap();
    }
    state
        .materialize_transaction_local_objects_for_workspace_switch(&mut objects)
        .unwrap();
    state.restore_transaction(None).unwrap();

    state.enter_transaction(contender).unwrap();
    if write {
        let error = state
            .acquire_tref_write_for_transaction_ref_handle(&mut objects, handle)
            .unwrap_err();
        assert!(
            error.to_string().contains("transaction write conflict"),
            "{error:?}"
        );
    } else {
        assert!(
            state
                .acquire_tref_write_for_transaction_ref_handle(&mut objects, handle)
                .unwrap(),
            "the reference permits a writer after an optimistic reader"
        );
    }
    state.abort().unwrap();
    state.restore_transaction(Some(owner)).unwrap();
    if !write {
        let error = state.validate_active_object_reads(&objects).unwrap_err();
        assert!(
            error.to_string().contains("transaction read conflict"),
            "{error:?}"
        );
    }
    state.abort_allocated_objects(&mut objects).unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn transaction_local_object_abort_discards_without_shared_object_cleanup() {
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    let local = state
        .allocate_transaction_local_array(vec![ObjectValue::I32(1)], None)
        .unwrap();
    let handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, local, |_| false)
        .unwrap();

    assert_eq!(objects.live_count(), 0);
    assert_eq!(state.allocated_object_count_for_test(), 1);

    state.abort().unwrap();

    assert!(state.active_transaction().is_none());
    assert_eq!(objects.live_count(), 0);
    assert!(
        objects
            .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(handle))
            .is_err()
    );
    assert_eq!(state.allocated_object_count_for_test(), 0);
}

#[test]
fn transaction_local_handles_are_not_reused_after_abort() {
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    let first = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(1)], None)
        .unwrap();
    let first_handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, first, |_| false)
        .unwrap();
    state.abort().unwrap();
    objects.next_transaction_ref_handle = native_volatile_handle_for_test(first_handle);

    state.begin().unwrap();
    let second = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(2)], None)
        .unwrap();
    let second_handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, second, |_| false)
        .unwrap();

    assert_ne!(first_handle, second_handle);
    assert_eq!(
        native_volatile_handle_for_test(second_handle),
        native_volatile_handle_for_test(first_handle)
            .checked_add(super::object_value::TRANSACTION_OBJECT_REF_HANDLE_STEP)
            .unwrap_or(super::object_value::TRANSACTION_OBJECT_REF_HANDLE_STEP)
    );
    assert_eq!(
        state.known_object_id_for_transaction_ref_handle(&objects, first_handle),
        None
    );

    state.abort().unwrap();
}

#[test]
fn transaction_local_promoted_handles_are_not_reused_after_pre_lp_abort() {
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    let local = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(1)], None)
        .unwrap();
    let handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, local, |_| false)
        .unwrap();
    state
        .stage_global_owned(None, 0, GlobalSnapshot::TxnRef(handle))
        .unwrap();

    let promoted = state
        .promote_transaction_object_graph_for_test(&mut objects, local)
        .unwrap();
    let mut publications = Vec::new();
    assert!(
        state
            .commit_object_payloads_into(&mut objects, &mut publications)
            .unwrap()
    );
    assert_eq!(
        objects
            .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(handle))
            .unwrap(),
        promoted
    );
    let root_delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    assert!(
        root_delta
            .roots
            .values()
            .any(|roots| roots.contains(&promoted))
    );

    state.abort_allocated_objects(&mut objects).unwrap();

    assert_eq!(
        state.known_object_id_for_transaction_ref_handle(&objects, handle),
        None
    );
    assert!(
        objects
            .object_id_for_transaction_ref_handle(native_volatile_handle_for_test(handle))
            .is_err()
    );

    let bridge_target = objects.allocate_struct(vec![ObjectValue::I32(2)]).unwrap();
    let error = objects
        .ensure_live_gc_ref_bridge_available(native_volatile_handle_for_test(handle), "struct")
        .unwrap_err();
    assert!(
        error.to_string().contains(
            "transactional object GC ref collides with reserved transaction object handle"
        )
    );
    let error = objects
        .associate_live_gc_ref_for_transaction_bridge(
            native_volatile_handle_for_test(handle),
            bridge_target,
        )
        .unwrap_err();
    assert!(
        error.to_string().contains(
            "transactional object GC ref collides with reserved transaction object handle"
        )
    );

    objects.next_transaction_ref_handle = native_volatile_handle_for_test(handle);

    state.begin().unwrap();
    let second = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(3)], None)
        .unwrap();
    let second_handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, second, |_| false)
        .unwrap();

    assert_ne!(second_handle, handle);
    assert_eq!(
        native_volatile_handle_for_test(second_handle),
        native_volatile_handle_for_test(handle)
            .checked_add(super::object_value::TRANSACTION_OBJECT_REF_HANDLE_STEP)
            .unwrap_or(super::object_value::TRANSACTION_OBJECT_REF_HANDLE_STEP)
    );

    state.abort().unwrap();
}

#[test]
fn transaction_local_reserved_handles_block_live_gc_bridge_registration() {
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    let local = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(1)], None)
        .unwrap();
    let handle = state
        .transaction_ref_handle_for_object_id_avoiding(&mut objects, local, |_| false)
        .unwrap();
    let bridge_target = objects.allocate_struct(vec![ObjectValue::I32(2)]).unwrap();

    let error = objects
        .ensure_live_gc_ref_bridge_available(native_volatile_handle_for_test(handle), "struct")
        .unwrap_err();
    assert!(
        error.to_string().contains(
            "transactional object GC ref collides with reserved transaction object handle"
        )
    );
    let error = objects
        .associate_live_gc_ref_for_transaction_bridge(
            native_volatile_handle_for_test(handle),
            bridge_target,
        )
        .unwrap_err();
    assert!(
        error.to_string().contains(
            "transactional object GC ref collides with reserved transaction object handle"
        )
    );
    assert!(objects.live_bridge_gc_refs_to_objects.is_empty());
    assert!(objects.object_to_live_bridge_gc_ref.is_empty());

    state.abort().unwrap();

    let error = objects
        .ensure_live_gc_ref_bridge_available(native_volatile_handle_for_test(handle), "struct")
        .unwrap_err();
    assert!(
        error.to_string().contains(
            "transactional object GC ref collides with reserved transaction object handle"
        )
    );
    let error = objects
        .associate_live_gc_ref_for_transaction_bridge(
            native_volatile_handle_for_test(handle),
            bridge_target,
        )
        .unwrap_err();
    assert!(
        error.to_string().contains(
            "transactional object GC ref collides with reserved transaction object handle"
        )
    );
    assert!(objects.live_bridge_gc_refs_to_objects.is_empty());
    assert!(objects.object_to_live_bridge_gc_ref.is_empty());
}

#[test]
fn transaction_object_tarray_helpers_stage_whole_object_and_commit_ranges() {
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_array(vec![
            ObjectValue::I32(0),
            ObjectValue::I32(1),
            ObjectValue::I32(2),
            ObjectValue::I32(3),
            ObjectValue::I32(4),
        ])
        .unwrap();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();

    assert_eq!(state.read_array_len(&mut objects, object).unwrap(), 5);
    assert_eq!(
        state.read_array_element(&mut objects, object, 2).unwrap(),
        ObjectValue::I32(2)
    );

    state
        .stage_array_element(&mut objects, object, 2, ObjectValue::I32(20))
        .unwrap();
    state
        .fill_array_range(&mut objects, object, 3, 2, ObjectValue::I32(9))
        .unwrap();
    state
        .copy_array_range(&mut objects, object, 0, object, 2, 3)
        .unwrap();
    state
        .write_array_range(
            &mut objects,
            object,
            1,
            vec![ObjectValue::I32(30), ObjectValue::I32(31)],
        )
        .unwrap();

    assert_eq!(
        state.read_object_payload(&mut objects, object).unwrap(),
        ObjectPayload::Array(vec![
            ObjectValue::I32(20),
            ObjectValue::I32(30),
            ObjectValue::I32(31),
            ObjectValue::I32(9),
            ObjectValue::I32(9),
        ])
    );
    assert_eq!(
        objects.payload(object).unwrap(),
        ObjectPayload::Array(vec![
            ObjectValue::I32(0),
            ObjectValue::I32(1),
            ObjectValue::I32(2),
            ObjectValue::I32(3),
            ObjectValue::I32(4),
        ])
    );
    assert!(state.owns_granule_write(objects.granule_id(object).unwrap()));

    assert!(state.commit_object_payloads(&mut objects).unwrap());
    state.complete_commit().unwrap();

    assert_eq!(
        objects.payload(object).unwrap(),
        ObjectPayload::Array(vec![
            ObjectValue::I32(20),
            ObjectValue::I32(30),
            ObjectValue::I32(31),
            ObjectValue::I32(9),
            ObjectValue::I32(9),
        ])
    );
}

#[test]
fn transaction_object_tarray_range_helpers_validate_bounds() {
    let mut objects = ObjectTable::default();
    let object = objects.allocate_array(vec![ObjectValue::I32(0)]).unwrap();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();

    let error = state
        .read_array_element(&mut objects, object, 1)
        .unwrap_err();
    assert!(error.to_string().contains("out of bounds array access"));

    let error = state
        .fill_array_range(&mut objects, object, 1, 1, ObjectValue::I32(3))
        .unwrap_err();
    assert!(error.to_string().contains("out of bounds array access"));
}

#[test]
fn transaction_object_ti31_is_immediate_and_does_not_allocate_object_record() {
    let objects = ObjectTable::default();
    let mut state = TransactionState::default();

    state.begin().unwrap();

    let positive = state.create_i31(0x4000_0001).unwrap();
    assert_eq!(positive.get_u(), 0x4000_0001);
    assert_eq!(positive.get_s(), -0x3fff_ffff);

    let negative = state.create_i31(-1).unwrap();
    assert_eq!(negative.get_u(), 0x7fff_ffff);
    assert_eq!(negative.get_s(), -1);

    assert_eq!(objects.live_count(), 0);
    assert_eq!(objects.slot_count(), 0);
}

#[test]
fn transaction_object_unsupported_textern_promotion_aborts_transaction() {
    let mut state = TransactionState::default();

    state.begin().unwrap();

    let error = state
        .promote_extern_ref_for_persistence(0x1234)
        .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("persistent extern object promotion is not supported")
    );
    assert!(state.active_transaction().is_none());
}

#[test]
fn shared_runtime_object_read_validation_uses_same_version_for_unpublished_object() {
    let runtime = TransactionRegionRuntime::new_for_test();
    let mut objects = ObjectTable::default();
    objects.set_shared_region_runtime(Some(runtime.clone()));
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x714, vec![ObjectValue::I32(1)])
        .unwrap();
    let mut state = TransactionState::default();
    state.begin_with_region_runtime(&runtime).unwrap();

    state.acquire_object_read(&mut objects, object).unwrap();
    state.validate_active_object_reads(&objects).unwrap();
}

#[test]
fn two_stores_conflict_on_same_persistent_object_write() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let tx_log_path = dir
        .path()
        .join("two-store-persistent-object-write-conflict.bin");
    let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64)?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();

    let mut publisher_objects = ObjectTable::default();
    let object = publisher_objects
        .allocate_persistent_struct_for_gc_ref(0x7152, vec![ObjectValue::I32(1)])?;
    let mut publisher_state = TransactionState::new_for_test_with_durable_log(
        TransactionId::from_raw(0x717),
        durable_log,
    );
    publisher_state.shared_region_runtime = Some(runtime.clone());

    publisher_state.acquire_object_write(&mut publisher_objects, object)?;
    publisher_state.stage_struct_field(&mut publisher_objects, object, 0, ObjectValue::I32(11))?;
    commit_active_file_backed_publications_for_test(
        0x717,
        &mut publisher_objects,
        &mut publisher_state,
    )?;
    assert!(runtime.persistent_object_directory_entry(object)?.is_some());

    let mut first_objects = ObjectTable::default();
    first_objects.set_shared_region_runtime(Some(runtime.clone()));
    assert!(first_objects.refresh_persistent_object_from_shared_directory(object)?);

    let mut second_objects = ObjectTable::default();
    second_objects.set_shared_region_runtime(Some(runtime.clone()));
    assert!(second_objects.refresh_persistent_object_from_shared_directory(object)?);

    let mut first_state = TransactionState::default();
    let first_tx = first_state.begin_with_region_runtime(&runtime)?;
    first_state.acquire_object_write(&mut first_objects, object)?;
    assert!(first_state.owns_object_write(object));
    first_state.restore_transaction(None)?;
    assert!(first_state.transaction_is_open(first_tx));

    let mut second_state = TransactionState::default();
    let second_tx = second_state.begin_with_region_runtime(&runtime)?;
    assert!(second_state.transaction_is_open(second_tx));
    if transaction_cc_is_ownerless_multiwriter() {
        second_state.acquire_object_write(&mut second_objects, object)?;
        assert!(second_state.owns_object_write(object));
    } else {
        let error = second_state
            .acquire_object_write(&mut second_objects, object)
            .unwrap_err();
        assert!(
            error.to_string().contains("transaction write conflict")
                || error
                    .to_string()
                    .contains("transaction conflict would wait"),
            "{error:?}"
        );
        assert!(!second_state.owns_object_write(object));
    }

    second_state.abort()?;
    first_state.restore_transaction(Some(first_tx))?;
    first_state.abort()?;
    assert_eq!(current_thread_transaction_for_test(), None);
    Ok(())
}

#[test]
fn second_store_deref_refreshes_stale_persistent_object_cache() -> Result<()> {
    assert_second_store_reads_latest_persistent_object_after_first_store_commits()
}

#[test]
fn second_store_reads_latest_persistent_object_after_first_store_commits() -> Result<()> {
    assert_second_store_reads_latest_persistent_object_after_first_store_commits()
}

fn assert_second_store_reads_latest_persistent_object_after_first_store_commits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let tx_log_path = dir.path().join("tx-log.bin");
    let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64)?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();

    let mut publisher_objects = ObjectTable::default();
    let object = publisher_objects
        .allocate_persistent_struct_for_gc_ref(0x7150, vec![ObjectValue::I32(1)])?;
    let mut publisher_state = TransactionState::new_for_test_with_durable_log(
        TransactionId::from_raw(0x715),
        durable_log,
    );
    publisher_state.shared_region_runtime = Some(runtime.clone());

    publisher_state.acquire_object_write(&mut publisher_objects, object)?;
    publisher_state.stage_struct_field(&mut publisher_objects, object, 0, ObjectValue::I32(11))?;
    commit_active_file_backed_publications_for_test(
        0x715,
        &mut publisher_objects,
        &mut publisher_state,
    )?;
    assert!(runtime.persistent_object_directory_entry(object)?.is_some());
    assert_eq!(runtime.persistent_object_directory_version(object)?, 1);

    let mut observer_objects = ObjectTable::default();
    observer_objects.set_shared_region_runtime(Some(runtime.clone()));
    assert!(observer_objects.refresh_persistent_object_from_shared_directory(object)?);
    assert_eq!(
        observer_objects.payload(object)?,
        ObjectPayload::Struct(vec![ObjectValue::I32(11)])
    );

    // This positive case currently exercises acquisition-side refresh: the
    // observer acquires read only after the shared directory has advanced.
    let second_tx = publisher_state.begin_with_region_runtime(&runtime)?;
    publisher_state.acquire_object_write(&mut publisher_objects, object)?;
    publisher_state.stage_struct_field(&mut publisher_objects, object, 0, ObjectValue::I32(22))?;
    commit_active_file_backed_publications_for_test(
        u32::try_from(second_tx.as_raw())?,
        &mut publisher_objects,
        &mut publisher_state,
    )?;
    assert!(runtime.persistent_object_directory_entry(object)?.is_some());
    assert_eq!(runtime.persistent_object_directory_version(object)?, 2);
    assert_eq!(
        observer_objects.payload(object)?,
        ObjectPayload::Struct(vec![ObjectValue::I32(11)])
    );

    let mut observer_state = TransactionState::default();
    observer_state.begin_with_region_runtime(&runtime)?;
    observer_state.acquire_object_read(&mut observer_objects, object)?;
    assert_eq!(
        observer_state.read_object_payload(&mut observer_objects, object)?,
        ObjectPayload::Struct(vec![ObjectValue::I32(22)])
    );
    observer_state.abort()?;
    assert_eq!(current_thread_transaction_for_test(), None);
    Ok(())
}

#[test]
fn transaction_object_header_records_object_metadata() {
    let mut heap = object_heap::ObjectHeap::default();
    let object_id = ObjectId { object_index: 17 };
    let payload = ObjectPayload::Struct(vec![
        ObjectValue::I32(11),
        ObjectValue::Ref(Some(ObjectId { object_index: 3 })),
    ]);

    let handle = heap
        .allocate_record(object_id, 1, ObjectKind::Struct, 0x23, 41, &payload)
        .unwrap();
    let header = heap.header(handle).unwrap();

    assert_eq!(header.object_id, object_id.object_index);
    assert_eq!(header.version, 1);
    assert_eq!(header.kind, ObjectKind::Struct as u16);
    assert_eq!(header.flags, 0x23);
    assert_eq!(header.type_layout_id, 41);
    assert_eq!(header.record_len, heap.record_len(handle).unwrap());
}

#[test]
fn transaction_object_array_header_records_length() {
    let mut heap = object_heap::ObjectHeap::default();
    let object_id = ObjectId { object_index: 9 };
    let payload = ObjectPayload::Array(vec![
        ObjectValue::I64(1),
        ObjectValue::Ref(Some(ObjectId { object_index: 4 })),
        ObjectValue::Ref(None),
    ]);

    let handle = heap
        .allocate_record(object_id, 2, ObjectKind::Array, 0, 7, &payload)
        .unwrap();
    let header = heap.array_header(handle).unwrap();

    assert_eq!(header.base.object_id, object_id.object_index);
    assert_eq!(header.base.version, 2);
    assert_eq!(header.base.kind, ObjectKind::Array as u16);
    assert_eq!(header.base.type_layout_id, 7);
    assert_eq!(header.length, 3);
    assert_eq!(header.base.record_len, heap.record_len(handle).unwrap());
}

#[test]
fn transaction_object_heap_writes_records_to_block_region() {
    let mut heap = object_heap::ObjectHeap::default();
    let payload = ObjectPayload::Struct(vec![ObjectValue::I32(0x1122_3344)]);

    let handle = heap
        .allocate_record(
            ObjectId { object_index: 17 },
            3,
            ObjectKind::Struct,
            0x23,
            41,
            &payload,
        )
        .unwrap();

    let bytes = heap.record_bytes_for_test(handle).unwrap();
    let payload_offset = core::mem::size_of::<object_heap::TxObjectHeader>();
    assert_eq!(heap.record_offset_for_test(handle).unwrap(), 0);
    assert_eq!(
        u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
        heap.record_len(handle).unwrap()
    );
    assert_eq!(u64::from_le_bytes(bytes[8..16].try_into().unwrap()), 17);
    assert_eq!(u32::from_le_bytes(bytes[16..20].try_into().unwrap()), 3);
    assert_eq!(
        u16::from_le_bytes(bytes[20..22].try_into().unwrap()),
        ObjectKind::Struct as u16
    );
    assert_eq!(u16::from_le_bytes(bytes[22..24].try_into().unwrap()), 0x23);
    assert_eq!(u32::from_le_bytes(bytes[24..28].try_into().unwrap()), 41);
    assert_eq!(
        ObjectValueAbi::from_parts(
            u32::from_le_bytes(
                bytes[payload_offset..payload_offset + 4]
                    .try_into()
                    .unwrap()
            ),
            u64::from_le_bytes(
                bytes[payload_offset + 4..payload_offset + 12]
                    .try_into()
                    .unwrap()
            ),
            u64::from_le_bytes(
                bytes[payload_offset + 12..payload_offset + 20]
                    .try_into()
                    .unwrap()
            ),
        )
        .unwrap()
        .to_object_value()
        .unwrap(),
        ObjectValue::I32(0x1122_3344)
    );
}

#[test]
fn transaction_object_heap_marks_allocated_lines() {
    let mut heap = object_heap::ObjectHeap::default();
    let handle = heap
        .allocate_record(
            ObjectId { object_index: 3 },
            4,
            ObjectKind::Struct,
            0,
            0,
            &ObjectPayload::Struct(vec![ObjectValue::I64(9)]),
        )
        .unwrap();

    assert_eq!(heap.block_region_block_size_for_test(), 512 * 1024);
    assert_eq!(heap.immix_line_size_for_test(), 256);
    assert!(heap.line_mark_for_record_for_test(handle).unwrap());
}

#[test]
fn transaction_object_heap_grows_past_initial_chunk() {
    let mut heap = object_heap::ObjectHeap::default();
    let payload = ObjectPayload::Array(vec![
        ObjectValue::I32(7);
        (heap.block_region_block_size_for_test() * 4 / 20) + 1
    ]);

    let handle = heap
        .allocate_record(
            ObjectId { object_index: 4 },
            1,
            ObjectKind::Array,
            0,
            0,
            &payload,
        )
        .unwrap();
    let location = heap.record_location_for_test(handle).unwrap();

    assert!(location.chunk_blocks > 4);
    assert_eq!(location.data_block, location.chunk_start_block);
    assert_eq!(
        heap.record_bytes_for_test(handle).unwrap().len() as u64,
        heap.record_len(handle).unwrap()
    );
    assert!(heap.line_mark_for_record_for_test(handle).unwrap());
}

#[test]
fn transaction_object_heap_records_block_locations() {
    let mut heap = object_heap::ObjectHeap::default();
    let payload = ObjectPayload::Struct(vec![ObjectValue::I64(1)]);

    let first = heap
        .allocate_record(
            ObjectId { object_index: 5 },
            1,
            ObjectKind::Struct,
            0,
            0,
            &payload,
        )
        .unwrap();
    let second = heap
        .allocate_record(
            ObjectId { object_index: 6 },
            1,
            ObjectKind::Struct,
            0,
            0,
            &payload,
        )
        .unwrap();

    let first_location = heap.record_location_for_test(first).unwrap();
    let second_location = heap.record_location_for_test(second).unwrap();

    assert_eq!(first_location.chunk_start_block, 0);
    assert_eq!(first_location.data_block, 0);
    assert_eq!(first_location.data_offset, 0);
    assert_eq!(first_location.record_len, heap.record_len(first).unwrap());
    assert_eq!(first_location.chunk_blocks, 4);
    assert_eq!(second_location.chunk_start_block, 0);
    assert_eq!(second_location.data_block, 0);
    assert!(second_location.data_offset > first_location.data_offset);
}

#[test]
fn transaction_object_id_stays_stable_when_record_handle_changes() {
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_struct(vec![ObjectValue::I32(1), ObjectValue::Ref(None)])
        .unwrap();

    let first_handle = objects.current_record_handle_for_test(object).unwrap();
    let first_version = objects.version(object).unwrap();

    objects
        .update_payload(
            object,
            ObjectPayload::Struct(vec![
                ObjectValue::I32(2),
                ObjectValue::Ref(Some(ObjectId { object_index: 99 })),
            ]),
        )
        .unwrap();

    let second_handle = objects.current_record_handle_for_test(object).unwrap();
    let second_version = objects.version(object).unwrap();

    assert_eq!(object, ObjectId { object_index: 0 });
    assert_ne!(first_handle, second_handle);
    assert!(second_version > first_version);
}

#[test]
fn persistent_gc_copy_refreshes_record_version_without_changing_object_id() {
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
            0x9100,
            910,
            1,
            vec![ObjectValue::I32(7)],
        )
        .unwrap();
    let before = objects.pending_publication_for_test(object).unwrap();
    let copied = objects
        .persistent_gc_copy_publication_for_test(object)
        .unwrap();

    assert_eq!(before.logical_id, copied.logical_id);
    assert!(copied.version > before.version);
    assert_eq!(
        objects
            .pending_publication_for_test(object)
            .unwrap()
            .version,
        before.version
    );
    assert_eq!(
        objects
            .install_persistent_gc_copied_publication_for_test(&copied)
            .unwrap(),
        object
    );
    assert_eq!(
        objects
            .pending_publication_for_test(object)
            .unwrap()
            .version,
        copied.version
    );
    assert_eq!(
        objects.payload(object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(7)])
    );
}

#[test]
fn transaction_object_records_serialize_version() {
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_struct(vec![ObjectValue::I32(1), ObjectValue::Ref(None)])
        .unwrap();

    let first_handle = objects.current_record_handle_for_test(object).unwrap();
    let first_bytes = objects.heap.record_bytes_for_test(first_handle).unwrap();
    let first_version = u32::from_le_bytes(first_bytes[16..20].try_into().unwrap());

    objects
        .update_payload(
            object,
            ObjectPayload::Struct(vec![
                ObjectValue::I32(2),
                ObjectValue::Ref(Some(ObjectId { object_index: 99 })),
            ]),
        )
        .unwrap();

    let second_handle = objects.current_record_handle_for_test(object).unwrap();
    let second_bytes = objects.heap.record_bytes_for_test(second_handle).unwrap();
    let second_version = u32::from_le_bytes(second_bytes[16..20].try_into().unwrap());

    assert_eq!(first_version, 1);
    assert_eq!(second_version, 2);
}

#[test]
fn commit_publishes_struct_object_update() {
    let mut objects = ObjectTable::default();
    let object = objects.allocate_struct(vec![ObjectValue::I32(1)]).unwrap();

    let pub_ = objects.pending_publication_for_test(object).unwrap();
    let (domain, object_id) =
        crate::runtime::vm::unpack_object_granule_id(pub_.logical_id).unwrap();
    assert_eq!(domain, crate::runtime::vm::PackedGranuleDomain::TStruct);
    assert_eq!(object_id, object.object_index);
    assert_eq!(
        pub_.kind,
        crate::runtime::vm::PackedGranuleDomain::TStruct as u16
    );
    assert_eq!(pub_.version, 1);
}

#[test]
fn commit_publishes_array_object_update() {
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_array(vec![ObjectValue::Ref(None), ObjectValue::I64(9)])
        .unwrap();

    let pub_ = objects.pending_publication_for_test(object).unwrap();
    let (domain, object_id) =
        crate::runtime::vm::unpack_object_granule_id(pub_.logical_id).unwrap();
    assert_eq!(domain, crate::runtime::vm::PackedGranuleDomain::TArray);
    assert_eq!(object_id, object.object_index);
    assert_eq!(
        pub_.kind,
        crate::runtime::vm::PackedGranuleDomain::TArray as u16
    );
    assert_eq!(pub_.version, 1);
}

#[test]
fn persistent_publication_traces_object_id_after_live_bridge_maps_are_cleared() -> Result<()> {
    let mut objects = ObjectTable::default();
    let child = objects.allocate_persistent_struct_for_gc_ref(0x801, vec![ObjectValue::I32(10)])?;
    let parent = objects
        .allocate_persistent_struct_for_gc_ref(0x802, vec![ObjectValue::Ref(Some(child))])?;

    let publication = objects.pending_publication_for_test(parent)?;
    objects.live_bridge_gc_refs_to_objects.clear();
    objects.object_to_live_bridge_gc_ref.clear();

    let refs = objects.trace_object_ids(parent)?;
    assert_eq!(refs, vec![child]);
    let (domain, object_id) = crate::runtime::vm::unpack_object_granule_id(publication.logical_id)?;
    assert_eq!(domain, crate::runtime::vm::PackedGranuleDomain::TStruct);
    assert_eq!(object_id, parent.object_index);
    Ok(())
}

#[test]
fn object_table_rebuilds_latest_slots_from_heap_publication_metadata() {
    let mut objects = ObjectTable::default();
    let first = objects
        .allocate_struct(vec![ObjectValue::I32(1), ObjectValue::Ref(None)])
        .unwrap();
    let second = objects
        .allocate_array(vec![ObjectValue::Ref(Some(first)), ObjectValue::I64(7)])
        .unwrap();

    objects
        .update_payload(
            first,
            ObjectPayload::Struct(vec![ObjectValue::I32(2), ObjectValue::Ref(Some(second))]),
        )
        .unwrap();

    let first_latest_handle = objects.current_record_handle_for_test(first).unwrap();
    let second_latest_handle = objects.current_record_handle_for_test(second).unwrap();
    let first_latest_payload = objects.payload(first).unwrap();
    let second_latest_payload = objects.payload(second).unwrap();

    objects.slots.clear();
    objects.free_list.clear();
    objects.live_bridge_gc_refs_to_objects.clear();
    objects.object_to_live_bridge_gc_ref.clear();
    objects.next_version = 0;
    objects.live_count = 0;

    objects.rebuild_volatile_index_from_heap().unwrap();

    assert_eq!(
        objects.current_record_handle_for_test(first).unwrap(),
        first_latest_handle
    );
    assert_eq!(
        objects.current_record_handle_for_test(second).unwrap(),
        second_latest_handle
    );
    assert_eq!(objects.payload(first).unwrap(), first_latest_payload);
    assert_eq!(objects.payload(second).unwrap(), second_latest_payload);
    assert_eq!(objects.live_count(), 2);
}

#[test]
fn object_index_rebuilds_from_recovered_object_winners() {
    let region = sample_region_with_two_object_winners();
    let recovered = crate::runtime::vm::recover_region_for_test(&region).unwrap();
    // Explicit publication inventory for this isolated parser/ObjectTable/marker fixture.
    let (winners, recovered_source) =
        copy_recovered_winners_from_view_into_synthetic_source_for_test(
            &region.view(),
            &recovered
                .materialize_objects_for_diagnostics(&region.view())
                .unwrap(),
        );
    let mut objects = ObjectTable::default();

    objects
        .rebuild_from_recovery_with_source_for_test(
            &recovered.type_layouts,
            &winners,
            recovered_source.clone(),
        )
        .unwrap();

    assert_eq!(objects.live_count(), 2);
    assert!(
        objects
            .type_layouts()
            .contains(type_layout::TypeLayoutId::new(7).unwrap())
    );
    assert!(
        objects
            .type_layouts()
            .contains(type_layout::TypeLayoutId::new(9).unwrap())
    );
    assert!(objects.live_bridge_gc_refs_to_objects.is_empty());
    assert!(objects.object_to_live_bridge_gc_ref.is_empty());
    assert_eq!(
        objects.kind(ObjectId { object_index: 41 }).unwrap(),
        ObjectKind::Struct
    );
    assert_eq!(
        objects
            .live_slot(ObjectId { object_index: 41 })
            .unwrap()
            .type_layout_id,
        7
    );
    assert_eq!(
        objects.payload(ObjectId { object_index: 41 }).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(1), ObjectValue::Ref(None)])
    );
    assert_eq!(
        objects.kind(ObjectId { object_index: 42 }).unwrap(),
        ObjectKind::Array
    );
    assert_eq!(
        objects
            .live_slot(ObjectId { object_index: 42 })
            .unwrap()
            .type_layout_id,
        9
    );
    assert_eq!(
        objects.payload(ObjectId { object_index: 42 }).unwrap(),
        ObjectPayload::Array(vec![
            ObjectValue::Ref(Some(ObjectId { object_index: 41 })),
            ObjectValue::I64(9),
        ])
    );
}

#[test]
fn transaction_object_scanner_returns_embedded_refs_from_struct_and_array_payloads() {
    let mut struct_heap = object_heap::ObjectHeap::default();
    let struct_handle = struct_heap
        .allocate_record(
            ObjectId { object_index: 1 },
            5,
            ObjectKind::Struct,
            0,
            3,
            &ObjectPayload::Struct(vec![
                ObjectValue::I32(7),
                ObjectValue::Ref(Some(ObjectId { object_index: 11 })),
                ObjectValue::Ref(None),
                ObjectValue::V128([0; 16]),
                ObjectValue::Ref(Some(ObjectId { object_index: 12 })),
            ]),
        )
        .unwrap();

    assert_eq!(
        struct_heap.trace_object_ids(struct_handle).unwrap(),
        vec![ObjectId { object_index: 11 }, ObjectId { object_index: 12 }]
    );

    let mut array_heap = object_heap::ObjectHeap::default();
    let array_handle = array_heap
        .allocate_record(
            ObjectId { object_index: 2 },
            6,
            ObjectKind::Array,
            0,
            4,
            &ObjectPayload::Array(vec![
                ObjectValue::Ref(None),
                ObjectValue::Ref(Some(ObjectId { object_index: 21 })),
                ObjectValue::I64(4),
                ObjectValue::Ref(Some(ObjectId { object_index: 22 })),
            ]),
        )
        .unwrap();

    assert_eq!(
        array_heap.trace_object_ids(array_handle).unwrap(),
        vec![ObjectId { object_index: 21 }, ObjectId { object_index: 22 }]
    );
}

struct FileBackedRecoveredObjectCase {
    recovered_region: crate::runtime::vm::RecoveredRegion,
    object_winners: Vec<crate::runtime::vm::RecoveredObjectWinner>,
    rebuilt: ObjectTable,
}

/// Native execution fixtures use the same runtime for file creation, reader
/// admission and publication. Parser-only fixtures keep their metadata APIs.
fn file_backed_fixture_state_for_test(
    path: &std::path::Path,
    num_blocks: u32,
    transaction: TransactionId,
    runtime: Option<TransactionRegionRuntime>,
) -> Result<TransactionState> {
    #[cfg(feature = "transaction-address-offset")]
    let runtime = Some(runtime.unwrap_or_default());
    #[cfg(feature = "transaction-address-offset")]
    let log = TxDurableLog::create_file_backed_for_execution(
        path,
        num_blocks,
        None,
        runtime.as_ref().unwrap().storage_execution_owner()?,
    )?;
    #[cfg(not(feature = "transaction-address-offset"))]
    let log = TxDurableLog::create_file_backed(path, num_blocks)?;
    let mut state = TransactionState::new_for_test_with_durable_log(transaction, log);
    #[cfg(feature = "transaction-address-offset")]
    state.set_shared_region_runtime(runtime);
    #[cfg(not(feature = "transaction-address-offset"))]
    {
        state.shared_region_runtime = runtime;
    }
    state.prepare_publication_for_test()?;
    Ok(state)
}

fn inspect_file_backed_object_layout_case_for_test<T, F>(
    txid: u32,
    prepare: F,
) -> Result<(T, FileBackedRecoveredObjectCase)>
where
    F: FnOnce(&mut ObjectTable, &mut TransactionState) -> Result<T>,
{
    let dir = tempfile::tempdir()?;
    let tx_log_path = dir.path().join("tx-log.bin");
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = file_backed_fixture_state_for_test(
        &tx_log_path,
        64,
        TransactionId::from_raw(u64::from(txid)),
        None,
    )?;
    let mut objects = ObjectTable::default();
    // The callback may acquire permissions or inspect native sources. Give it
    // the admitted runtime from the outset, before it prepares object state.
    let (publication_stream, publication_txid) = state.prepare_publication_for_test()?;
    let expected = prepare(&mut objects, &mut state)?;
    let mut publications = Vec::new();
    ensure!(
        state.commit_object_payloads_into(&mut objects, &mut publications)?,
        "expected staged persistent object publications"
    );
    let markers = state.publish_object_publications_before_commit_with_markers(
        publication_stream,
        publication_txid,
        &objects,
        &publications,
    )?;
    let marker = markers
        .last()
        .copied()
        .context("expected committed persistent object publication")?;
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    state.publish_commit_lp(publication_stream, publication_txid, marker)?;
    state.install_committed_mapped_object_publications(&mut objects, &publications, &markers)?;
    drop(state);
    // These fixtures exercise payload/layout decoding, not durable root admission.
    let (recovered_region, object_winners) =
        inspect_file_backed_object_publications_for_test(&tx_log_path)?;
    let mut rebuilt = ObjectTable::default();
    rebuilt.rebuild_from_recovery_with_source_for_test(
        &recovered_region.type_layouts,
        &object_winners,
        recovered_mapped_source_for_test(&recovered_region),
    )?;
    let recovered = FileBackedRecoveredObjectCase {
        recovered_region,
        object_winners,
        rebuilt,
    };
    Ok((expected, recovered))
}

fn recover_file_backed_objects_from_path_for_test(
    path: &std::path::Path,
) -> Result<FileBackedRecoveredObjectCase> {
    let recovered_region =
        crate::runtime::vm::block_region::reopen_and_recover_file_backed_region_for_test(path)?;
    let object_winners = recovered_region.committed_object_winners()?;
    let mut rebuilt = ObjectTable::default();
    rebuilt.rebuild_from_recovery_with_source_for_test(
        &recovered_region.type_layouts,
        &object_winners,
        recovered_mapped_source_for_test(&recovered_region),
    )?;
    Ok(FileBackedRecoveredObjectCase {
        recovered_region,
        object_winners,
        rebuilt,
    })
}

fn recover_file_backed_recovery_inputs_for_test(
    path: &std::path::Path,
) -> Result<(
    crate::runtime::vm::RecoveredRegion,
    Vec<crate::runtime::vm::RecoveredObjectWinner>,
)> {
    recover_file_backed_recovery_inputs_with_runtime_for_test(path, None)
}

fn open_file_backed_fixture_region_for_test(
    path: &std::path::Path,
    runtime: Option<&TransactionRegionRuntime>,
) -> Result<crate::runtime::vm::block_region::FileBackedMemoryBlockRegion> {
    let owner = runtime
        .map(TransactionRegionRuntime::storage_execution_owner)
        .transpose()?;
    crate::runtime::vm::block_region::FileBackedMemoryBlockRegion::open_with_execution_owner(
        path, owner,
    )
}

fn recover_file_backed_recovery_inputs_with_runtime_for_test(
    path: &std::path::Path,
    runtime: Option<&TransactionRegionRuntime>,
) -> Result<(
    crate::runtime::vm::RecoveredRegion,
    Vec<crate::runtime::vm::RecoveredObjectWinner>,
)> {
    let region = open_file_backed_fixture_region_for_test(path, runtime)?;
    let recovered_region =
        crate::runtime::vm::block_region::recover_file_backed_region_snapshot(&region)?;
    let object_winners = recovered_region.committed_object_winners()?;
    Ok((recovered_region, object_winners))
}

/// Explicit storage inspection for parser and physical-chunk tests. Semantic
/// recovery continues to use `recover_file_backed_recovery_inputs_for_test`.
fn inspect_file_backed_object_publications_for_test(
    path: &std::path::Path,
) -> Result<(
    crate::runtime::vm::RecoveredRegion,
    Vec<crate::runtime::vm::RecoveredObjectWinner>,
)> {
    inspect_file_backed_object_publications_with_runtime_for_test(path, None)
}

fn inspect_file_backed_object_publications_with_runtime_for_test(
    path: &std::path::Path,
    runtime: Option<&TransactionRegionRuntime>,
) -> Result<(
    crate::runtime::vm::RecoveredRegion,
    Vec<crate::runtime::vm::RecoveredObjectWinner>,
)> {
    let region = open_file_backed_fixture_region_for_test(path, runtime)?;
    let recovered = crate::runtime::vm::block_region::recover_file_backed_region_snapshot(&region)?;
    let winners = recovered.materialize_objects_for_diagnostics(&region.view())?;
    Ok((recovered, winners))
}

fn recovered_object_winner_by_id_for_test<'a>(
    winners: &'a [crate::runtime::vm::RecoveredObjectWinner],
    object_id: ObjectId,
) -> &'a crate::runtime::vm::RecoveredObjectWinner {
    winners
        .iter()
        .find(|winner| winner.object_id == object_id.object_index)
        .unwrap_or_else(|| {
            panic!(
                "missing recovered object winner for object id {}; recovered object ids: {:?}",
                object_id.object_index,
                winners
                    .iter()
                    .map(|winner| winner.object_id)
                    .collect::<Vec<_>>()
            )
        })
}

fn file_backed_recovered_chunk_meta_for_test(
    path: &std::path::Path,
    winner: &crate::runtime::vm::RecoveredObjectWinner,
) -> Result<(u32, u32)> {
    file_backed_recovered_chunk_meta_with_runtime_for_test(path, winner, None)
}

fn file_backed_recovered_chunk_meta_with_runtime_for_test(
    path: &std::path::Path,
    winner: &crate::runtime::vm::RecoveredObjectWinner,
    runtime: Option<&TransactionRegionRuntime>,
) -> Result<(u32, u32)> {
    let region = open_file_backed_fixture_region_for_test(path, runtime)?;
    let meta = region.block_meta(winner.data_block).with_context(|| {
        format!(
            "failed to read chunk metadata for recovered object {} at data block {}",
            winner.object_id, winner.data_block
        )
    })?;
    Ok((meta.chunk_start, meta.generation))
}

fn commit_file_backed_publications_for_test<T, F>(
    txid: u32,
    prepare: F,
) -> Result<(
    T,
    crate::runtime::vm::RecoveredRegion,
    Vec<crate::runtime::vm::RecoveredObjectWinner>,
)>
where
    F: FnOnce(&mut ObjectTable, &mut TransactionState) -> Result<T>,
{
    let dir = tempfile::tempdir()?;
    let tx_log_path = dir.path().join("tx-log.bin");
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = file_backed_fixture_state_for_test(
        &tx_log_path,
        64,
        TransactionId::from_raw(u64::from(txid)),
        None,
    )?;
    let mut objects = ObjectTable::default();

    // Admit the execution owner before the callback can acquire permissions or
    // capture mapped readers, not only before the final publication encoding.
    let (publication_stream, publication_txid) = state.prepare_publication_for_test()?;
    let expected = prepare(&mut objects, &mut state)?;
    let mut publications = Vec::new();
    state.promote_persistent_references_before_commit(&mut objects)?;
    state.commit_object_payloads_into(&mut objects, &mut publications)?;
    let root_delta = state.staged_persistent_root_delta(&objects)?;
    let persistent_gc_delta = state.persistent_gc_commit_delta(&objects, &publications)?;
    publications.extend(state.persistent_root_publications(&root_delta)?);

    let markers = state.publish_object_publications_before_commit_with_markers(
        publication_stream,
        publication_txid,
        &objects,
        &publications,
    )?;
    if let Some(marker) = markers.last().copied() {
        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        state.publish_commit_lp(publication_stream, publication_txid, marker)?;
    }
    state.install_committed_mapped_object_publications(&mut objects, &publications, &markers)?;
    // Shared root versions belong to the active terminal workspace. Install
    // its reserved delta before completing cleanup, as the production path does.
    state.complete_commit_with_persistent_root_delta_for_test(root_delta)?;
    let _ = state
        .observe_persistent_gc_commit_delta_after_commit(&mut objects, &persistent_gc_delta)?;
    drop(state);

    let (recovered_region, object_winners) =
        recover_file_backed_recovery_inputs_for_test(&tx_log_path)?;
    Ok((expected, recovered_region, object_winners))
}

fn commit_active_file_backed_publications_for_test(
    txid: u32,
    objects: &mut ObjectTable,
    state: &mut TransactionState,
) -> Result<()> {
    // Shared fixtures can already contain physical versions. Bind before graph
    // closure or source capture, not merely before the eventual log write.
    let (publication_stream, publication_txid) = state.prepare_publication_for_test()?;
    ensure!(
        publication_txid == txid,
        "fixture publication transaction ID changed"
    );
    let mut publications = Vec::new();
    state.promote_persistent_references_before_commit(objects)?;
    state.commit_object_payloads_into(objects, &mut publications)?;
    let root_delta = state.staged_persistent_root_delta(objects)?;
    let persistent_gc_delta = state.persistent_gc_commit_delta(objects, &publications)?;
    publications.extend(state.persistent_root_publications(&root_delta)?);

    let markers = state.publish_object_publications_before_commit_with_markers(
        publication_stream,
        publication_txid,
        objects,
        &publications,
    )?;
    if let Some(marker) = markers.last().copied() {
        let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
        state.publish_commit_lp(publication_stream, publication_txid, marker)?;
    }
    state.install_committed_mapped_object_publications(objects, &publications, &markers)?;
    state.complete_commit_with_persistent_root_delta_for_test(root_delta)?;
    let _ = state.observe_persistent_gc_commit_delta_after_commit(objects, &persistent_gc_delta)?;
    Ok(())
}

fn recover_file_backed_object_without_layout_metadata_for_test(
    publication: &persist::PendingPublication,
) -> Result<crate::runtime::vm::RecoveredRegion> {
    let dir = tempfile::tempdir()?;
    let tx_log_path = dir.path().join("tx-log.bin");
    let mut durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64)?;
    let stream_id = 41;
    let txid = 41;
    // This deliberately omits schema registration to test recovery's layout
    // check. Build a valid current-format image, not an unbound application
    // publication whose admission fails before that check.
    persist::test_support::publish_raw_publications_for_test(
        &mut durable_log,
        stream_id,
        txid,
        core::slice::from_ref(publication),
    )?;
    drop(durable_log);
    crate::runtime::vm::block_region::publish_committed_global_object_root(&tx_log_path, 42, 41)?;
    crate::runtime::vm::block_region::reopen_and_recover_file_backed_region_for_test(&tx_log_path)
}

#[test]
fn persistent_root_commit_publishes_global_root_record() {
    let (root, recovered_region, _) =
        commit_file_backed_publications_for_test(701, |objects, state| {
            let root = objects
                .allocate_persistent_struct_for_gc_ref(0x701, vec![ObjectValue::I32(1)])
                .unwrap();
            state.acquire_object_write(objects, root)?;
            state.stage_struct_field(objects, root, 0, ObjectValue::I32(9))?;
            state.stage_global(0, GlobalSnapshot::GcRef(0x701))?;
            Ok(root)
        })
        .unwrap();

    assert_eq!(recovered_region.root_object_ids, vec![root.object_index]);
}

#[test]
fn persistent_promotion_commit_path_publishes_promoted_root_object() {
    let (source, recovered_region, object_winners) =
        commit_file_backed_publications_for_test(703, |objects, state| {
            let source = objects
                .allocate_struct_for_gc_ref(0x736, vec![ObjectValue::I32(36)])
                .unwrap();
            state.stage_global(0, GlobalSnapshot::GcRef(0x736))?;
            Ok(source)
        })
        .unwrap();

    assert_ne!(recovered_region.root_object_ids, vec![source.object_index]);
    assert_eq!(object_winners.len(), 1);
    assert_eq!(
        recovered_region.root_object_ids,
        vec![object_winners[0].object_id]
    );
}

#[test]
fn persistent_root_only_commit_uses_selected_addressing_publication() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("root-only.bin");
    let log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(701), log);
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x702, vec![ObjectValue::I32(2)])
        .unwrap();
    state.acquire_object_write(&mut objects, root).unwrap();
    state
        .stage_struct_field(&mut objects, root, 0, ObjectValue::I32(9))
        .unwrap();
    let (first_stream, first_txid) = state.prepare_publication_for_test().unwrap();
    assert_eq!(first_txid, 701);
    commit_active_file_backed_publications_for_test(first_txid, &mut objects, &mut state).unwrap();
    let (_, before) = inspect_file_backed_object_publications_with_runtime_for_test(
        &path,
        state.shared_region_runtime_for_publication(),
    )
    .unwrap();
    assert_eq!(before.len(), 1);

    let tx = state.begin().unwrap();
    state.stage_global(0, GlobalSnapshot::GcRef(0x702)).unwrap();
    let mut publications = Vec::new();
    state
        .commit_object_payloads_into(&mut objects, &mut publications)
        .unwrap();
    assert!(
        publications.is_empty(),
        "root-only transaction has no changed object body"
    );
    let (second_stream, second_txid) = state.prepare_publication_for_test().unwrap();
    assert_eq!(u64::from(second_txid), tx.as_raw());
    // The Store keeps its clean stream lease for the next transaction.
    assert_eq!(second_stream, first_stream);
    commit_active_file_backed_publications_for_test(second_txid, &mut objects, &mut state).unwrap();
    drop(state);

    let (recovered, winners) = recover_file_backed_recovery_inputs_for_test(&path).unwrap();
    assert_eq!(recovered.root_object_ids, vec![root.object_index]);
    assert_eq!(
        recovered.application_frontier,
        BTreeMap::from([(first_stream, 2)])
    );
    #[cfg(not(feature = "transaction-address-offset"))]
    assert_eq!(
        winners, before,
        "root-only final LP preserves the committed body and version"
    );
    #[cfg(feature = "transaction-address-offset")]
    {
        assert_eq!(winners.len(), before.len());
        let previous = recovered_object_winner_by_id_for_test(&before, root);
        let current = recovered_object_winner_by_id_for_test(&winners, root);
        assert_eq!(current.version, previous.version);
        assert_eq!(
            (current.data_block, current.data_offset),
            (previous.data_block, previous.data_offset)
        );
        let replay = recover_file_backed_objects_from_path_for_test(&path).unwrap();
        assert_eq!(
            replay.rebuilt.payload(root).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(9)])
        );
    }
}

#[test]
fn persistent_root_publications_distinguish_global_instances() {
    let mut objects = ObjectTable::default();
    objects
        .allocate_persistent_struct_for_gc_ref(0x703, vec![ObjectValue::I32(3)])
        .unwrap();
    objects
        .allocate_persistent_struct_for_gc_ref(0x704, vec![ObjectValue::I32(4)])
        .unwrap();

    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(703));
    state
        .stage_global_owned(
            Some(InstanceId::from_u32(1)),
            0,
            GlobalSnapshot::GcRef(0x703),
        )
        .unwrap();
    state
        .stage_global_owned(
            Some(InstanceId::from_u32(2)),
            0,
            GlobalSnapshot::GcRef(0x704),
        )
        .unwrap();

    let delta = state.staged_persistent_root_delta(&objects).unwrap();
    let publications = state.persistent_root_publications(&delta).unwrap();

    assert_eq!(publications.len(), 2);
    assert_ne!(publications[0].logical_id, publications[1].logical_id);
}

mod persistent_ref_promotion_boundary {
    use super::*;

    #[test]
    fn persistent_root_commit_rejects_unknown_volatile_gc_ref() {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let objects = ObjectTable::default();
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(704));

        state.stage_global(0, GlobalSnapshot::GcRef(0x704)).unwrap();
        let err = state
            .staged_persistent_root_delta(&objects)
            .unwrap_err()
            .to_string();

        assert_eq!(
            err,
            "volatile GC reference promotion into persistent object graph is not implemented yet"
        );
    }

    #[test]
    fn persistent_root_commit_rejects_known_non_persistent_gc_ref() {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut objects = ObjectTable::default();
        objects
            .allocate_struct_for_gc_ref(0x706, vec![ObjectValue::I32(6)])
            .unwrap();
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(706));

        state.stage_global(0, GlobalSnapshot::GcRef(0x706)).unwrap();
        let err = state
            .staged_persistent_root_delta(&objects)
            .unwrap_err()
            .to_string();

        assert_eq!(
            err,
            "volatile GC reference promotion into persistent object graph is not implemented yet"
        );
    }

    #[test]
    fn persistent_object_payload_commit_rejects_unknown_volatile_gc_ref() {
        let mut objects = ObjectTable::default();
        let object = objects
            .allocate_persistent_struct_for_gc_ref(
                0x705,
                vec![ObjectValue::Ref(Some(ObjectId { object_index: 77 }))],
            )
            .unwrap();

        let err = objects
            .object_pending_publication(object)
            .unwrap_err()
            .to_string();

        assert_eq!(
            err,
            "volatile GC reference promotion into persistent object graph is not implemented yet"
        );
    }

    #[test]
    fn persistent_payload_rejects_unpromoted_volatile_ref() -> Result<()> {
        let mut objects = ObjectTable::default();
        let volatile = objects.allocate_struct_for_gc_ref(0x901, vec![ObjectValue::I32(1)])?;
        let persistent = objects
            .allocate_persistent_struct_for_gc_ref(0x902, vec![ObjectValue::Ref(Some(volatile))])?;

        let err = objects
            .pending_publication_for_test(persistent)
            .unwrap_err();
        assert!(
            err.to_string()
                .contains(VOLATILE_GC_REF_PROMOTION_UNIMPLEMENTED)
        );
        Ok(())
    }
}

mod persistent_promotion_reservation {
    use super::*;

    #[test]
    fn promotion_reserves_new_persistent_object_id_without_reusing_source() {
        let mut objects = ObjectTable::default();
        let source = objects
            .allocate_struct_for_gc_ref(0x710, vec![ObjectValue::I32(7)])
            .unwrap();

        let promoted = objects
            .reserve_persistent_object_id_for_promotion(
                ObjectKind::Struct,
                TypeLayoutId::DEFAULT_STRUCT,
            )
            .unwrap();

        assert_ne!(promoted, source);
        assert!(!objects.is_persistent(source).unwrap());
        assert!(objects.is_persistent(promoted).unwrap());
        assert_eq!(
            objects.payload(promoted).unwrap(),
            ObjectPayload::Struct(Vec::new())
        );
        assert_eq!(
            objects.known_object_id_for_live_gc_ref_bridge(0x710),
            Some(source)
        );
    }

    #[test]
    fn promotion_fill_preserves_payload_and_type_layout() {
        let mut objects = ObjectTable::default();
        let promoted = objects
            .reserve_persistent_object_id_for_promotion(
                ObjectKind::Array,
                TypeLayoutId::DEFAULT_ARRAY,
            )
            .unwrap();

        objects
            .fill_reserved_persistent_object_for_promotion(
                promoted,
                ObjectPayload::Array(vec![ObjectValue::I32(1), ObjectValue::I32(2)]),
            )
            .unwrap();

        assert_eq!(
            objects.payload(promoted).unwrap(),
            ObjectPayload::Array(vec![ObjectValue::I32(1), ObjectValue::I32(2)])
        );
        assert_eq!(
            objects.live_slot(promoted).unwrap().type_layout_id,
            TypeLayoutId::DEFAULT_ARRAY.get()
        );
    }

    #[test]
    fn promotion_fill_preserves_registered_non_default_type_layout() {
        let mut objects = ObjectTable::default();
        let layout = type_layout::PersistentTypeLayout::Struct {
            id: type_layout::TypeLayoutId::new(111).unwrap(),
            fingerprint: 0x0111_0000_0000_0011,
            body_size: 16,
            fields: vec![type_layout::StructTraceField {
                field_index: 0,
                field_offset: 0,
                value_size: 8,
                kind: type_layout::TraceSlotKind::Scalar,
            }],
        };
        objects.register_type_layout(layout.clone()).unwrap();

        let promoted = objects
            .reserve_persistent_object_id_for_promotion(ObjectKind::Struct, layout.id())
            .unwrap();

        assert_eq!(
            objects.live_slot(promoted).unwrap().type_layout_id,
            layout.id().get()
        );

        objects
            .fill_reserved_persistent_object_for_promotion(
                promoted,
                ObjectPayload::Struct(vec![ObjectValue::I32(3)]),
            )
            .unwrap();

        assert_eq!(
            objects.live_slot(promoted).unwrap().type_layout_id,
            layout.id().get()
        );
        assert_eq!(
            objects.payload(promoted).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(3)])
        );
    }

    #[test]
    fn promotion_fill_rejects_non_persistent_target() {
        let mut objects = ObjectTable::default();
        let target = objects.allocate_struct(vec![ObjectValue::I32(1)]).unwrap();

        let err = objects
            .fill_reserved_persistent_object_for_promotion(
                target,
                ObjectPayload::Struct(vec![ObjectValue::I32(2)]),
            )
            .unwrap_err();

        assert!(
            err.to_string()
                .contains("promotion target object must be persistent")
        );
    }

    #[test]
    fn promotion_fill_rejects_kind_mismatch() {
        let mut objects = ObjectTable::default();
        let target = objects
            .reserve_persistent_object_id_for_promotion(
                ObjectKind::Struct,
                TypeLayoutId::DEFAULT_STRUCT,
            )
            .unwrap();

        let err = objects
            .fill_reserved_persistent_object_for_promotion(
                target,
                ObjectPayload::Array(vec![ObjectValue::I32(2)]),
            )
            .unwrap_err();

        assert!(
            err.to_string()
                .contains("promotion target object kind does not match promoted payload")
        );
    }

    #[test]
    fn promotion_fill_rejects_payload_with_volatile_object_ref() {
        let mut objects = ObjectTable::default();
        let volatile = objects.allocate_struct(vec![ObjectValue::I32(4)]).unwrap();
        let target = objects
            .reserve_persistent_object_id_for_promotion(
                ObjectKind::Struct,
                TypeLayoutId::DEFAULT_STRUCT,
            )
            .unwrap();

        let err = objects
            .fill_reserved_persistent_object_for_promotion(
                target,
                ObjectPayload::Struct(vec![ObjectValue::Ref(Some(volatile))]),
            )
            .unwrap_err();

        assert_eq!(
            err.to_string(),
            "volatile GC reference promotion into persistent object graph is not implemented yet"
        );
    }

    #[test]
    fn promotion_fill_rejects_payload_with_missing_object_ref() {
        let mut objects = ObjectTable::default();
        let target = objects
            .reserve_persistent_object_id_for_promotion(
                ObjectKind::Struct,
                TypeLayoutId::DEFAULT_STRUCT,
            )
            .unwrap();

        let err = objects
            .fill_reserved_persistent_object_for_promotion(
                target,
                ObjectPayload::Struct(vec![ObjectValue::Ref(Some(ObjectId { object_index: 404 }))]),
            )
            .unwrap_err();

        assert_eq!(
            err.to_string(),
            "volatile GC reference promotion into persistent object graph is not implemented yet"
        );
    }
}

mod persistent_promotion_graph {
    use super::*;

    #[test]
    fn promotion_maps_volatile_struct_to_new_persistent_object_id() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let source = objects
            .allocate_struct_for_gc_ref(0x720, vec![ObjectValue::I32(7)])
            .unwrap();
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(720));

        let promoted = state
            .promote_transaction_object_graph_for_test(&mut objects, source)
            .unwrap();

        assert_ne!(promoted, source);
        assert!(!objects.is_persistent(source).unwrap());
        assert!(objects.is_persistent(promoted).unwrap());
        assert_eq!(state.promoted_object_for_test(source), Some(promoted));
        assert_eq!(
            state.staged_object_payload_for_test(promoted).unwrap(),
            &ObjectPayload::Struct(vec![ObjectValue::I32(7)])
        );
    }

    #[test]
    fn promotion_preserves_shared_volatile_array_source_runtime_type() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let runtime_type_index = wasmtime_environ::VMSharedTypeIndex::new(0x721);
        let source = objects
            .allocate_array_for_gc_ref(0x726, vec![ObjectValue::I32(6)])
            .unwrap();
        objects
            .set_runtime_type_index(source, runtime_type_index)
            .unwrap();
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(726));

        let promoted = state
            .promote_transaction_object_graph_for_test(&mut objects, source)
            .unwrap();

        assert_eq!(
            objects.runtime_type_index(promoted).unwrap(),
            Some(runtime_type_index)
        );
        assert_eq!(
            state.staged_object_payload_for_test(promoted).unwrap(),
            &ObjectPayload::Array(vec![ObjectValue::I32(6)])
        );
    }

    #[test]
    fn promotion_preserves_shared_volatile_struct_source_runtime_type() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let runtime_type_index = wasmtime_environ::VMSharedTypeIndex::new(0x722);
        let source = objects
            .allocate_struct_for_gc_ref(0x727, vec![ObjectValue::I32(7)])
            .unwrap();
        objects
            .set_runtime_type_index(source, runtime_type_index)
            .unwrap();
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(727));

        let promoted = state
            .promote_transaction_object_graph_for_test(&mut objects, source)
            .unwrap();

        assert_eq!(
            objects.runtime_type_index(promoted).unwrap(),
            Some(runtime_type_index)
        );
        assert_eq!(
            state.staged_object_payload_for_test(promoted).unwrap(),
            &ObjectPayload::Struct(vec![ObjectValue::I32(7)])
        );
    }

    #[test]
    fn promotion_rewrites_child_refs_to_promoted_targets() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let child = objects
            .allocate_struct_for_gc_ref(0x721, vec![ObjectValue::I32(1)])
            .unwrap();
        let root = objects
            .allocate_struct_for_gc_ref(0x722, vec![ObjectValue::Ref(Some(child))])
            .unwrap();
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(721));

        let promoted_root = state
            .promote_transaction_object_graph_for_test(&mut objects, root)
            .unwrap();
        let promoted_child = state.promoted_object_for_test(child).unwrap();

        assert_ne!(promoted_root, root);
        assert_ne!(promoted_child, child);
        assert_eq!(
            state.staged_object_payload_for_test(promoted_root).unwrap(),
            &ObjectPayload::Struct(vec![ObjectValue::Ref(Some(promoted_child))])
        );
        assert_eq!(
            state
                .staged_object_payload_for_test(promoted_child)
                .unwrap(),
            &ObjectPayload::Struct(vec![ObjectValue::I32(1)])
        );
    }

    #[test]
    fn promotion_preserves_cycles_with_reserved_object_ids() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let left = objects
            .allocate_struct_for_gc_ref(0x723, vec![ObjectValue::Ref(None)])
            .unwrap();
        let right = objects
            .allocate_struct_for_gc_ref(0x724, vec![ObjectValue::Ref(Some(left))])
            .unwrap();
        objects
            .update_payload(
                left,
                ObjectPayload::Struct(vec![ObjectValue::Ref(Some(right))]),
            )
            .unwrap();
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(723));

        let promoted_left = state
            .promote_transaction_object_graph_for_test(&mut objects, left)
            .unwrap();
        let promoted_right = state.promoted_object_for_test(right).unwrap();

        assert_eq!(
            state.staged_object_payload_for_test(promoted_left).unwrap(),
            &ObjectPayload::Struct(vec![ObjectValue::Ref(Some(promoted_right))])
        );
        assert_eq!(
            state
                .staged_object_payload_for_test(promoted_right)
                .unwrap(),
            &ObjectPayload::Struct(vec![ObjectValue::Ref(Some(promoted_left))])
        );
    }

    #[test]
    fn promotion_preserves_inline_durable_values_inside_payload() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let func = DurableFuncIdentity {
            module_fingerprint: 0x724,
            function_index: 1,
            type_layout_id: type_layout::TypeLayoutId::BUILTIN_FUNC,
        };
        let extern_ = DurableExternIdentity {
            namespace: 7,
            handle: 0x726,
            type_layout_id: type_layout::TypeLayoutId::BUILTIN_EXTERN,
        };
        let payload = ObjectPayload::Struct(vec![
            ObjectValue::I31(-17),
            ObjectValue::FuncRef(func),
            ObjectValue::ExternRef(extern_),
        ]);
        let source = objects
            .allocate_struct_for_gc_ref(
                0x724,
                match &payload {
                    ObjectPayload::Struct(fields) => fields.clone(),
                    ObjectPayload::Array(_) => unreachable!(),
                },
            )
            .unwrap();
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(724));

        let promoted = state
            .promote_transaction_object_graph_for_test(&mut objects, source)
            .unwrap();

        assert_ne!(promoted, source);
        assert!(objects.is_persistent(promoted).unwrap());
        assert_eq!(state.allocated_object_count_for_test(), 1);
        assert_eq!(
            state.staged_object_payload_for_test(promoted).unwrap(),
            &payload
        );
    }

    #[test]
    fn promotion_failure_rolls_back_earlier_promoted_siblings() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let good_child = objects
            .allocate_struct_for_gc_ref(0x727, vec![ObjectValue::I32(1)])
            .unwrap();
        let bad_child = ObjectId { object_index: 999 };
        let parent = objects
            .allocate_struct_for_gc_ref(
                0x728,
                vec![
                    ObjectValue::Ref(Some(good_child)),
                    ObjectValue::Ref(Some(bad_child)),
                ],
            )
            .unwrap();
        let initial_live_count = objects.live_count();
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(727));

        let err = state
            .promote_transaction_object_graph_for_test(&mut objects, parent)
            .unwrap_err();

        assert_eq!(
            err.to_string(),
            "object table slot is not live: ObjectId { object_index: 999 }"
        );
        assert_eq!(state.promoted_object_for_test(parent), None);
        assert_eq!(state.promoted_object_for_test(good_child), None);
        assert_eq!(state.promoted_object_for_test(bad_child), None);
        assert_eq!(state.allocated_object_count_for_test(), 0);
        assert_eq!(objects.live_count(), initial_live_count);
    }

    #[test]
    fn promotion_maps_survive_suspend_resume_and_clear_on_abort() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let source = objects
            .allocate_struct_for_gc_ref(0x731, vec![ObjectValue::I32(7)])
            .unwrap();
        let mut state = TransactionState::default();
        let first = TransactionId::from_raw(731);
        let second = TransactionId::from_raw(732);

        assert_eq!(state.enter_transaction(first).unwrap(), None);
        let promoted = state
            .promote_transaction_object_graph_for_test(&mut objects, source)
            .unwrap();
        assert_eq!(state.promoted_object_for_test(source), Some(promoted));
        assert!(state.staged_object_payload_for_test(promoted).is_some());

        assert_eq!(state.enter_transaction(second).unwrap(), Some(first));
        assert_eq!(state.promoted_object_for_test(source), None);

        state.restore_transaction(Some(first)).unwrap();
        assert_eq!(state.promoted_object_for_test(source), Some(promoted));
        assert!(state.staged_object_payload_for_test(promoted).is_some());

        state.abort_allocated_objects(&mut objects).unwrap();
        assert_eq!(state.active_transaction(), None);
        assert_eq!(state.promoted_object_for_test(source), None);
        assert!(state.staged_object_payload_for_test(promoted).is_none());
        assert_eq!(state.allocated_object_count_for_test(), 0);
        assert!(objects.kind(promoted).is_err());
    }
}

mod persistent_promotion_commit {
    use super::*;

    #[test]
    #[cfg(feature = "transaction-mvcc")]
    fn shared_global_visibility_uses_promoted_object_ids_not_local_handles() {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut objects = ObjectTable::default();
        let source = objects
            .allocate_struct_for_gc_ref(0x970, vec![ObjectValue::I32(37)])
            .unwrap();
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(970));
        let live = GlobalSnapshot::GcRef(0x970);
        state.stage_global(0, live).unwrap();
        state
            .promote_persistent_references_before_commit(&mut objects)
            .unwrap();
        let promoted = state.promoted_object_for_test(source).unwrap();
        assert_ne!(promoted, source);
        assert_eq!(
            state
                .global_snapshot_for_shared_visibility(&objects, live)
                .unwrap(),
            GlobalSnapshot::PersistentObjectRef(promoted)
        );
        for scalar in [GlobalSnapshot::I32(37), GlobalSnapshot::GcRef(0)] {
            assert_eq!(
                state
                    .global_snapshot_for_shared_visibility(&objects, scalar)
                    .unwrap(),
                scalar
            );
        }
        state.abort_allocated_objects(&mut objects).unwrap();
    }

    #[derive(Default)]
    struct FakeOrdinaryGcPromotionAdapter {
        sources: BTreeMap<u32, OrdinaryGcPromotionSource>,
    }

    impl FakeOrdinaryGcPromotionAdapter {
        fn with_source(mut self, gc_ref: u32, source: OrdinaryGcPromotionSource) -> Self {
            self.sources.insert(gc_ref, source);
            self
        }
    }

    impl OrdinaryGcPromotionAdapter for FakeOrdinaryGcPromotionAdapter {
        fn promotion_source_for_gc_ref(
            &mut self,
            _object_table: &mut ObjectTable,
            gc_ref: u32,
        ) -> Result<Option<OrdinaryGcPromotionSource>> {
            Ok(self.sources.get(&gc_ref).cloned())
        }
    }

    #[test]
    fn root_delta_promotes_known_non_persistent_gc_ref() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let source = objects
            .allocate_struct_for_gc_ref(0x730, vec![ObjectValue::I32(30)])
            .unwrap();
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(730));
        state.stage_global(0, GlobalSnapshot::GcRef(0x730)).unwrap();

        state
            .promote_persistent_references_before_commit(&mut objects)
            .unwrap();
        let delta = state.staged_persistent_root_delta(&objects).unwrap();
        let promoted = state.promoted_object_for_test(source).unwrap();

        assert_eq!(
            delta
                .roots
                .get(&PersistentRootKey::Global {
                    instance: None,
                    global_index: 0
                })
                .cloned()
                .unwrap(),
            object_set([promoted])
        );
    }

    #[test]
    fn transaction_ref_handle_roots_are_not_promoted_as_ordinary_gc_refs() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let root = objects
            .allocate_persistent_struct_for_gc_ref(0x737, vec![ObjectValue::I32(77)])
            .unwrap();
        let handle = transaction_volatile_ref_for_test(
            objects.transaction_ref_handle_for_object_id(root).unwrap(),
        );
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(737));

        state
            .stage_global(0, GlobalSnapshot::TxnRef(handle))
            .unwrap();
        state
            .stage_table_element_owned(None, 2, 3, TableElementSnapshot::TxnRef(handle))
            .unwrap();

        assert!(
            !state
                .promote_persistent_references_before_commit(&mut objects)
                .unwrap()
        );
        let delta = state.staged_persistent_root_delta(&objects).unwrap();

        assert_eq!(
            delta
                .roots
                .get(&PersistentRootKey::Global {
                    instance: None,
                    global_index: 0,
                })
                .cloned()
                .unwrap(),
            object_set([root])
        );
        assert_eq!(
            delta
                .roots
                .get(&PersistentRootKey::TableElement(TableElementKey {
                    instance: None,
                    table_index: 2,
                    element_index: 3,
                }))
                .cloned()
                .unwrap(),
            object_set([root])
        );
    }

    #[test]
    fn root_delta_promotes_adapter_struct_gc_ref() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let mut adapter = FakeOrdinaryGcPromotionAdapter::default().with_source(
            0x900,
            OrdinaryGcPromotionSource::Struct {
                type_layout_id: type_layout::TypeLayoutId::DEFAULT_STRUCT,
                fields: vec![OrdinaryGcPromotionValue::I32(90)],
            },
        );
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(900));
        state.stage_global(0, GlobalSnapshot::GcRef(0x900)).unwrap();

        state
            .promote_persistent_references_before_commit_with_adapter(&mut objects, &mut adapter)
            .unwrap();
        let promoted = state.promoted_gc_ref_for_test(0x900).unwrap();
        let delta = state.staged_persistent_root_delta(&objects).unwrap();

        assert!(objects.is_persistent(promoted).unwrap());
        assert_eq!(
            state.staged_object_payload_for_test(promoted).unwrap(),
            &ObjectPayload::Struct(vec![ObjectValue::I32(90)])
        );
        assert_eq!(
            delta
                .roots
                .get(&PersistentRootKey::Global {
                    instance: None,
                    global_index: 0
                })
                .cloned()
                .unwrap(),
            object_set([promoted])
        );
    }

    #[test]
    fn live_transaction_ref_promotion_returns_tref_lockable_object() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let mut adapter = FakeOrdinaryGcPromotionAdapter::default().with_source(
            0x902,
            OrdinaryGcPromotionSource::Struct {
                type_layout_id: type_layout::TypeLayoutId::DEFAULT_STRUCT,
                fields: vec![OrdinaryGcPromotionValue::I64(901)],
            },
        );
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(901));

        let promoted = state
            .promote_gc_ref_for_live_transaction_ref_with_adapter(&mut objects, 0x902, &mut adapter)
            .unwrap()
            .unwrap();
        let handle = objects
            .transaction_ref_handle_for_object_id(promoted)
            .unwrap();

        assert_eq!(state.promoted_gc_ref_for_test(0x902), Some(promoted));
        assert!(objects.is_persistent(promoted).unwrap());
        assert_eq!(
            state.staged_object_payload_for_test(promoted).unwrap(),
            &ObjectPayload::Struct(vec![ObjectValue::I64(901)])
        );
        assert!(
            state
                .acquire_tref_read_for_transaction_ref_handle(
                    &mut objects,
                    transaction_volatile_ref_for_test(handle)
                )
                .unwrap()
        );
        assert!(state.owns_object_read(promoted));
        assert!(!state.owns_object_write(promoted));
    }

    #[test]
    fn persistent_write_promotion_reuses_promoted_gc_ref() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let mut adapter = FakeOrdinaryGcPromotionAdapter::default().with_source(
            0x950,
            OrdinaryGcPromotionSource::Struct {
                type_layout_id: type_layout::TypeLayoutId::DEFAULT_STRUCT,
                fields: vec![OrdinaryGcPromotionValue::I64(950)],
            },
        );
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(950));

        let first = state
            .promote_gc_ref_for_live_transaction_ref_with_adapter(&mut objects, 0x950, &mut adapter)
            .unwrap()
            .unwrap();
        let second = state
            .promote_gc_ref_for_live_transaction_ref_with_adapter(&mut objects, 0x950, &mut adapter)
            .unwrap()
            .unwrap();

        assert_eq!(first, second);
        assert_eq!(state.promoted_gc_ref_for_test(0x950), Some(first));
        assert!(objects.is_persistent(first).unwrap());
        assert_eq!(
            state.staged_object_payload_for_test(first).unwrap(),
            &ObjectPayload::Struct(vec![ObjectValue::I64(950)])
        );
    }

    #[test]
    fn global_write_promotion_reuses_promoted_gc_ref() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let mut adapter = FakeOrdinaryGcPromotionAdapter::default().with_source(
            0x952,
            OrdinaryGcPromotionSource::Struct {
                type_layout_id: type_layout::TypeLayoutId::DEFAULT_STRUCT,
                fields: vec![OrdinaryGcPromotionValue::I64(952)],
            },
        );
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(952));

        let promoted = state
            .promote_gc_ref_for_live_transaction_ref_with_adapter(&mut objects, 0x952, &mut adapter)
            .unwrap()
            .unwrap();
        state.stage_global(0, GlobalSnapshot::GcRef(0x952)).unwrap();
        state
            .promote_persistent_references_before_commit_with_adapter(&mut objects, &mut adapter)
            .unwrap();

        assert_eq!(state.promoted_gc_ref_for_test(0x952), Some(promoted));
    }

    #[test]
    fn adapter_promotion_rewrites_nested_refs_and_inline_i31_leaves() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let raw_i31 = ObjectTable::encode_raw_i31_ref(17) as u32;
        let mut adapter = FakeOrdinaryGcPromotionAdapter::default()
            .with_source(
                0x910,
                OrdinaryGcPromotionSource::Struct {
                    type_layout_id: type_layout::TypeLayoutId::DEFAULT_STRUCT,
                    fields: vec![
                        OrdinaryGcPromotionValue::GcRef(Some(0x912)),
                        OrdinaryGcPromotionValue::GcRef(Some(0x912)),
                        OrdinaryGcPromotionValue::GcRef(Some(raw_i31)),
                    ],
                },
            )
            .with_source(
                0x912,
                OrdinaryGcPromotionSource::Array {
                    type_layout_id: type_layout::TypeLayoutId::DEFAULT_ARRAY,
                    elements: vec![OrdinaryGcPromotionValue::I64(91)],
                },
            );
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(910));
        state.stage_global(0, GlobalSnapshot::GcRef(0x910)).unwrap();

        state
            .promote_persistent_references_before_commit_with_adapter(&mut objects, &mut adapter)
            .unwrap();

        let promoted_root = state.promoted_gc_ref_for_test(0x910).unwrap();
        let promoted_child = state.promoted_gc_ref_for_test(0x912).unwrap();
        assert_ne!(promoted_root, promoted_child);
        assert_eq!(
            state.staged_object_payload_for_test(promoted_root).unwrap(),
            &ObjectPayload::Struct(vec![
                ObjectValue::Ref(Some(promoted_child)),
                ObjectValue::Ref(Some(promoted_child)),
                ObjectValue::I31(17),
            ])
        );
        assert_eq!(
            state
                .staged_object_payload_for_test(promoted_child)
                .unwrap(),
            &ObjectPayload::Array(vec![ObjectValue::I64(91)])
        );
    }

    #[test]
    fn adapter_promotion_preserves_self_cycles() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let mut adapter = FakeOrdinaryGcPromotionAdapter::default().with_source(
            0x930,
            OrdinaryGcPromotionSource::Struct {
                type_layout_id: type_layout::TypeLayoutId::DEFAULT_STRUCT,
                fields: vec![OrdinaryGcPromotionValue::GcRef(Some(0x930))],
            },
        );
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(930));
        state.stage_global(0, GlobalSnapshot::GcRef(0x930)).unwrap();

        state
            .promote_persistent_references_before_commit_with_adapter(&mut objects, &mut adapter)
            .unwrap();

        let promoted = state.promoted_gc_ref_for_test(0x930).unwrap();
        assert_eq!(
            state.staged_object_payload_for_test(promoted).unwrap(),
            &ObjectPayload::Struct(vec![ObjectValue::Ref(Some(promoted))])
        );
    }

    #[test]
    fn adapter_promotion_remembers_top_level_durable_leaf_refs() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let func = DurableFuncIdentity {
            module_fingerprint: 0x940,
            function_index: 1,
            type_layout_id: type_layout::TypeLayoutId::BUILTIN_FUNC,
        };
        let mut adapter = FakeOrdinaryGcPromotionAdapter::default()
            .with_source(0x940, OrdinaryGcPromotionSource::FuncRef(func));
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(940));
        state.stage_global(0, GlobalSnapshot::GcRef(0x940)).unwrap();

        state
            .promote_persistent_references_before_commit_with_adapter(&mut objects, &mut adapter)
            .unwrap();
        let root_delta = state.staged_persistent_root_delta(&objects).unwrap();
        let gc_delta = state.persistent_gc_commit_delta(&objects, &[]).unwrap();

        assert_eq!(state.promoted_gc_ref_for_test(0x940), None);
        assert!(
            root_delta
                .roots
                .get(&PersistentRootKey::Global {
                    instance: None,
                    global_index: 0,
                })
                .unwrap()
                .is_empty()
        );
        assert!(gc_delta.new_roots.is_empty());
    }

    #[test]
    fn adapter_promotion_rolls_back_on_unsupported_child() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let mut adapter = FakeOrdinaryGcPromotionAdapter::default()
            .with_source(
                0x920,
                OrdinaryGcPromotionSource::Struct {
                    type_layout_id: type_layout::TypeLayoutId::DEFAULT_STRUCT,
                    fields: vec![OrdinaryGcPromotionValue::GcRef(Some(0x922))],
                },
            )
            .with_source(
                0x922,
                OrdinaryGcPromotionSource::Unsupported("host opaque object"),
            );
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(920));
        state.stage_global(0, GlobalSnapshot::GcRef(0x920)).unwrap();

        let err = state
            .promote_persistent_references_before_commit_with_adapter(&mut objects, &mut adapter)
            .unwrap_err();

        assert!(
            err.to_string()
                .contains("ordinary Wasmtime GC reference cannot be promoted: host opaque object"),
            "{err:?}"
        );
        assert_eq!(state.promoted_gc_ref_for_test(0x920), None);
        assert_eq!(state.promoted_gc_ref_for_test(0x922), None);
        assert_eq!(state.allocated_object_count_for_test(), 0);
        assert_eq!(objects.live_count(), 0);
    }

    #[test]
    fn root_delta_ignores_inline_i31_gc_ref_immediate() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let raw_i31 = ObjectTable::encode_raw_i31_ref(19) as u32;
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(732));
        state
            .stage_global(0, GlobalSnapshot::GcRef(raw_i31))
            .unwrap();

        state
            .promote_persistent_references_before_commit(&mut objects)
            .unwrap();
        let delta = state.staged_persistent_root_delta(&objects).unwrap();

        assert!(
            delta
                .roots
                .get(&PersistentRootKey::Global {
                    instance: None,
                    global_index: 0
                })
                .cloned()
                .unwrap_or_default()
                .is_empty()
        );
    }

    #[test]
    fn persistent_owner_payload_ref_promotes_child_before_publication() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let child = objects
            .allocate_struct_for_gc_ref(0x731, vec![ObjectValue::I32(31)])
            .unwrap();
        let owner = objects
            .allocate_persistent_struct_for_gc_ref(0x732, vec![ObjectValue::Ref(None)])
            .unwrap();
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(731));
        state.acquire_object_write(&mut objects, owner).unwrap();
        state
            .stage_struct_field(&mut objects, owner, 0, ObjectValue::Ref(Some(child)))
            .unwrap();

        state
            .promote_persistent_references_before_commit(&mut objects)
            .unwrap();
        let promoted_child = state.promoted_object_for_test(child).unwrap();

        assert_eq!(
            state.staged_object_payload_for_test(owner).unwrap(),
            &ObjectPayload::Struct(vec![ObjectValue::Ref(Some(promoted_child))])
        );
        assert_eq!(
            state
                .staged_object_payload_for_test(promoted_child)
                .unwrap(),
            &ObjectPayload::Struct(vec![ObjectValue::I32(31)])
        );
    }

    #[test]
    fn persistent_gc_delta_uses_promoted_root_after_precommit() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let source = objects
            .allocate_struct_for_gc_ref(0x734, vec![ObjectValue::I32(34)])
            .unwrap();
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(734));
        state.stage_global(0, GlobalSnapshot::GcRef(0x734)).unwrap();

        state
            .promote_persistent_references_before_commit(&mut objects)
            .unwrap();
        let promoted = state.promoted_object_for_test(source).unwrap();
        let delta = state.persistent_gc_commit_delta(&objects, &[]).unwrap();

        assert_eq!(delta.new_roots, object_set([promoted]));
    }

    #[test]
    #[cfg(not(feature = "transaction-mvcc"))]
    fn promotion_registers_source_object_read_for_validation() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let source = objects
            .allocate_struct_for_gc_ref(0x735, vec![ObjectValue::I32(35)])
            .unwrap();
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(735));
        state.stage_global(0, GlobalSnapshot::GcRef(0x735)).unwrap();

        state
            .promote_persistent_references_before_commit(&mut objects)
            .unwrap();
        objects
            .update_payload(source, ObjectPayload::Struct(vec![ObjectValue::I32(36)]))
            .unwrap();

        let error = state.commit_object_payloads(&mut objects).unwrap_err();

        assert!(
            error
                .to_string()
                .contains(transaction_cc_read_version_conflict_message())
        );
    }
}

mod persistent_promotion_abort {
    use super::*;

    #[test]
    fn abort_frees_promoted_objects_and_clears_promotion_map() {
        clear_current_thread_transaction_for_test();
        let mut objects = ObjectTable::default();
        let source = objects
            .allocate_struct_for_gc_ref(0x736, vec![ObjectValue::I32(36)])
            .unwrap();
        let raw_i31 = ObjectTable::encode_raw_i31_ref(37) as u32;
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(736));
        state.stage_global(0, GlobalSnapshot::GcRef(0x736)).unwrap();
        state
            .stage_global(1, GlobalSnapshot::GcRef(raw_i31))
            .unwrap();

        state
            .promote_persistent_references_before_commit(&mut objects)
            .unwrap();

        let promoted_object = state.promoted_object_for_test(source).unwrap();

        assert_eq!(state.allocated_object_count_for_test(), 1);
        assert!(
            state
                .staged_object_payload_for_test(promoted_object)
                .is_some()
        );

        state.abort_allocated_objects(&mut objects).unwrap();

        assert_eq!(state.active_transaction(), None);
        assert_eq!(state.promoted_object_for_test(source), None);
        assert!(
            state
                .staged_object_payload_for_test(promoted_object)
                .is_none()
        );
        assert_eq!(state.allocated_object_count_for_test(), 0);
        assert!(objects.kind(promoted_object).is_err());
    }
}

mod inline_durable_reference_values {
    use super::*;

    #[test]
    fn inline_i31_func_and_extern_values_round_trip_through_struct_payload() {
        let func = DurableFuncIdentity {
            module_fingerprint: 0x10_20_30_40_50_60_70_80,
            function_index: 7,
            type_layout_id: type_layout::TypeLayoutId::BUILTIN_FUNC,
        };
        let extern_ = DurableExternIdentity {
            namespace: 4,
            handle: 0xabc,
            type_layout_id: type_layout::TypeLayoutId::BUILTIN_EXTERN,
        };
        let payload = ObjectPayload::Struct(vec![
            ObjectValue::I31(-7),
            ObjectValue::FuncRef(func),
            ObjectValue::ExternRef(extern_),
        ]);
        let encoded = encode_object_record_for_test(
            10,
            1,
            type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
            &payload,
        )
        .unwrap();

        let mut heap = object_heap::ObjectHeap::default();
        let handle = heap.install_record_bytes(&encoded).unwrap();

        assert_eq!(heap.payload(handle).unwrap(), payload);
    }

    #[test]
    fn inline_value_object_kinds_are_rejected_as_standalone_objects() {
        let mut objects = ObjectTable::default();

        for kind in [ObjectKind::I31, ObjectKind::Func, ObjectKind::Extern] {
            let err = objects.allocate(kind).unwrap_err();
            assert!(
                err.to_string()
                    .contains("durable values, not object-table payloads"),
                "{err:?}"
            );
        }
    }
}

fn sample_region_with_two_object_winners() -> crate::runtime::vm::block_region::VMemoryBlockRegion {
    let mut region =
        crate::runtime::vm::block_region::VMemoryBlockRegion::new_for_test(32).unwrap();
    let stream1 = region.alloc_stream(1).unwrap();
    let stream2 = region.alloc_stream(2).unwrap();
    region
        .append_type_layout_metadata(&recovery_test_struct_layout(7))
        .unwrap();
    region
        .append_type_layout_metadata(&recovery_test_array_layout(9))
        .unwrap();

    let first = encoded_object_publication_for_recovery_test(
        41,
        1,
        7,
        ObjectPayload::Struct(vec![ObjectValue::I32(1), ObjectValue::Ref(None)]),
    );
    let second = encoded_object_publication_for_recovery_test(
        42,
        1,
        9,
        ObjectPayload::Array(vec![
            ObjectValue::Ref(Some(ObjectId { object_index: 41 })),
            ObjectValue::I64(9),
        ]),
    );

    append_committed_object_winner(&mut region, 1, stream1, 0, &first);
    append_committed_object_winner(&mut region, 2, stream2, 0, &second);

    region
}

fn recovery_test_struct_layout(layout_id: u32) -> type_layout::PersistentTypeLayout {
    type_layout::PersistentTypeLayout::Struct {
        id: type_layout::TypeLayoutId::new(layout_id).unwrap(),
        fingerprint: 0x5354_5255_4354_2000 | u64::from(layout_id),
        body_size: 40,
        fields: vec![
            type_layout::StructTraceField {
                field_index: 0,
                field_offset: 0,
                value_size: 4,
                kind: type_layout::TraceSlotKind::Scalar,
            },
            type_layout::StructTraceField {
                field_index: 1,
                field_offset: 20,
                value_size: 20,
                kind: type_layout::TraceSlotKind::ObjectRef,
            },
        ],
    }
}

fn recovery_test_array_layout(layout_id: u32) -> type_layout::PersistentTypeLayout {
    type_layout::PersistentTypeLayout::Array {
        id: type_layout::TypeLayoutId::new(layout_id).unwrap(),
        fingerprint: 0x4152_5241_5900_2000 | u64::from(layout_id),
        element_size: 20,
        element_kind: type_layout::TraceSlotKind::ObjectRef,
    }
}

fn encoded_object_publication_for_recovery_test(
    object_id: u64,
    version: u32,
    type_layout_id: u32,
    payload: ObjectPayload,
) -> persist::PendingPublication {
    persist::PendingPublication::persistent_object(
        match payload.kind() {
            ObjectKind::Struct => crate::runtime::vm::PackedGranuleDomain::TStruct,
            ObjectKind::Array => crate::runtime::vm::PackedGranuleDomain::TArray,
            _ => unreachable!(),
        },
        object_id,
        version,
        type_layout_id,
        encode_object_record_for_test(object_id, version, type_layout_id, &payload).unwrap(),
    )
    .unwrap()
}

fn recovered_object_winner_with_location_for_test(
    source: &crate::runtime::vm::block_region::SyntheticRecoveredWinnerSourceHandle,
    object_id: u64,
    version: u32,
    kind: u16,
    type_layout_id: u32,
    data_block: u32,
    data_offset: u32,
    record_bytes: Vec<u8>,
) -> crate::runtime::vm::RecoveredObjectWinner {
    let record_len = u64::try_from(record_bytes.len()).unwrap();
    let data_record_offset = register_recovered_object_record_in_synthetic_source_for_test(
        source,
        object_id,
        version,
        kind,
        type_layout_id,
        &record_bytes,
    );
    crate::runtime::vm::RecoveredObjectWinner {
        object_id,
        version,
        kind,
        type_layout_id,
        data_block,
        data_offset,
        data_record_offset,
        record_len,
    }
}

fn recovered_object_winner_for_test(
    source: &crate::runtime::vm::block_region::SyntheticRecoveredWinnerSourceHandle,
    object_id: u64,
    version: u32,
    kind: u16,
    type_layout_id: u32,
    record_bytes: Vec<u8>,
) -> crate::runtime::vm::RecoveredObjectWinner {
    recovered_object_winner_with_location_for_test(
        source,
        object_id,
        version,
        kind,
        type_layout_id,
        1,
        0,
        record_bytes,
    )
}

fn recovered_record_location_for_test(
    winner: &crate::runtime::vm::RecoveredObjectWinner,
) -> object_gc::PersistentRecoveredRecordLocation {
    let durable_record_len = winner.durable_data_record_len().unwrap();
    object_gc::PersistentRecoveredRecordLocation {
        object_id: ObjectId {
            object_index: winner.object_id,
        },
        version: winner.version,
        data_block: winner.data_block,
        data_offset: winner.data_offset,
        record_len: durable_record_len,
    }
}

fn recovered_mapped_source_for_test(
    recovered: &crate::runtime::vm::RecoveredRegion,
) -> alloc::sync::Arc<dyn crate::runtime::vm::block_region::MappedRegionSource> {
    recovered
        .cloned_mapped_region_source()
        .expect("recovered region should expose a mapped region source")
}

fn synthetic_recovered_mapped_source_for_test() -> (
    crate::runtime::vm::block_region::SyntheticRecoveredWinnerSourceHandle,
    alloc::sync::Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
) {
    let source = crate::runtime::vm::block_region::new_synthetic_recovered_winner_source_for_test();
    let mapped_source =
        crate::runtime::vm::block_region::synthetic_recovered_winner_source_for_test(&source);
    (source, mapped_source)
}

fn register_recovered_object_record_in_synthetic_source_for_test(
    source: &crate::runtime::vm::block_region::SyntheticRecoveredWinnerSourceHandle,
    object_id: u64,
    version: u32,
    kind: u16,
    type_layout_id: u32,
    record_bytes: &[u8],
) -> usize {
    let domain = match kind {
        value if value == ObjectKind::Struct as u16 => {
            crate::runtime::vm::PackedGranuleDomain::TStruct
        }
        value if value == ObjectKind::Array as u16 => {
            crate::runtime::vm::PackedGranuleDomain::TArray
        }
        _ => unreachable!("unsupported synthetic recovered object kind {kind}"),
    };
    let data_record = TMemory::encode_publication_data_record(
        crate::runtime::vm::pack_object_granule_id(domain, object_id).unwrap(),
        version,
        domain as u16,
        type_layout_id,
        record_bytes,
    )
    .unwrap();
    crate::runtime::vm::block_region::register_synthetic_recovered_winner_data_record_for_test(
        source,
        &data_record,
    )
}

fn copy_recovered_winners_from_view_into_synthetic_source_for_test(
    region: &crate::runtime::vm::block_region::BlockRegionBackendView<'_>,
    winners: &[crate::runtime::vm::RecoveredObjectWinner],
) -> (
    Vec<crate::runtime::vm::RecoveredObjectWinner>,
    alloc::sync::Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
) {
    let (source, mapped_source) = synthetic_recovered_mapped_source_for_test();
    let winners = winners
        .iter()
        .cloned()
        .map(|mut winner| {
            let mut record_bytes = Vec::new();
            winner
                .with_view_record_bytes(region, &mut |bytes| {
                    record_bytes.extend_from_slice(bytes);
                    Ok(())
                })
                .unwrap();
            winner.data_record_offset =
                register_recovered_object_record_in_synthetic_source_for_test(
                    &source,
                    winner.object_id,
                    winner.version,
                    winner.kind,
                    winner.type_layout_id,
                    &record_bytes,
                );
            winner
        })
        .collect();
    (winners, mapped_source)
}

fn synthetic_recovered_winners_for_test(
    build: impl FnOnce(
        &crate::runtime::vm::block_region::SyntheticRecoveredWinnerSourceHandle,
    ) -> Vec<crate::runtime::vm::RecoveredObjectWinner>,
) -> (
    Vec<crate::runtime::vm::RecoveredObjectWinner>,
    alloc::sync::Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
) {
    let (source, mapped_source) = synthetic_recovered_mapped_source_for_test();
    (build(&source), mapped_source)
}

fn append_committed_object_winner(
    region: &mut crate::runtime::vm::block_region::VMemoryBlockRegion,
    stream_id: u32,
    stream: crate::runtime::vm::block_region::StreamCursor,
    block_seq: u32,
    publication: &persist::PendingPublication,
) {
    let record = TMemory::encode_publication_data_record(
        publication.logical_id,
        publication.version,
        publication.kind,
        publication.type_layout_id,
        &publication.payload,
    )
    .unwrap();
    let location = region.append_data_record(stream, &record).unwrap();
    #[cfg(feature = "transaction-address-offset")]
    {
        let recovered = crate::runtime::vm::recover_region_for_test(region).unwrap();
        let meta = region.view().block_meta(location.data_block).unwrap();
        let assigned = [persist::DurableDataRecordPointer {
            chunk_start_block: location.chunk_start_block,
            data_block: location.data_block,
            data_offset: location.data_offset,
            data_block_generation: meta.generation,
            durable_region_index: 0,
        }];
        let encoded = persist::test_support::encode_persisted_publications_for_test(
            core::slice::from_ref(publication),
            &assigned,
            |object| {
                let previous = recovered
                    .winners
                    .iter()
                    .find(|winner| {
                        crate::runtime::vm::unpack_object_granule_id(winner.logical_id)
                            .is_ok_and(|(_, id)| id == object.object_index)
                    })
                    .context("fixture graph target has no committed publication")?;
                let meta = region.view().block_meta(previous.data_block)?;
                Ok(persist::DurableDataRecordPointer {
                    chunk_start_block: meta.chunk_start,
                    data_block: previous.data_block,
                    data_offset: previous.data_offset,
                    data_block_generation: meta.generation,
                    durable_region_index: 0,
                })
            },
        )
        .unwrap();
        let body = TMemory::encode_publication_data_record(
            publication.logical_id,
            publication.version,
            publication.kind,
            publication.type_layout_id,
            &encoded[0].payload,
        )
        .unwrap();
        assert_eq!(body.len(), record.len());
        let at = location.data_block as usize * crate::runtime::vm::block_region::BLOCK_SIZE
            + location.data_offset as usize;
        // The data reservation is not yet published by any LP.
        region.write(at, &body).unwrap();
    }
    let log_block = region.alloc_log_block(stream_id, block_seq).unwrap();
    let entry = TMemory::publication_log_entry(
        publication.logical_id,
        publication.version,
        stream_id << 1,
        location.data_block,
        location.data_offset,
        0,
        true,
    )
    .unwrap();
    write_log_entry_for_recovery_test(region, log_block, entry);
}

fn write_log_entry_for_recovery_test(
    region: &mut crate::runtime::vm::block_region::VMemoryBlockRegion,
    start_block: u32,
    entry: crate::runtime::vm::TxLogEntry,
) {
    let mut header = region.log_block_header(start_block).unwrap();
    header.entry_count = 1;
    let block_offset =
        usize::try_from(start_block).unwrap() * crate::runtime::vm::block_region::BLOCK_SIZE;
    region.write(block_offset, &header.as_bytes()).unwrap();
    let offset = block_offset + header.as_bytes().len();
    region
        .write(offset, &encode_tx_log_entry_for_recovery_test(entry))
        .unwrap();
}

fn encode_tx_log_entry_for_recovery_test(entry: crate::runtime::vm::TxLogEntry) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    bytes[0..8].copy_from_slice(&entry.logical_id.to_le_bytes());
    bytes[8..12].copy_from_slice(&entry.version.to_le_bytes());
    bytes[12..16].copy_from_slice(&entry.tx_meta.to_le_bytes());
    bytes[16..20].copy_from_slice(&entry.data_block.to_le_bytes());
    bytes[20..24].copy_from_slice(&entry.data_offset.to_le_bytes());
    bytes[24..28].copy_from_slice(&entry.crc32.to_le_bytes());
    bytes[28..32].copy_from_slice(&entry.entry_meta.to_le_bytes());
    bytes
}

#[test]
fn transaction_object_trace_descriptor_distinguishes_scalar_arrays() {
    let mut heap = object_heap::ObjectHeap::default();
    let handle = heap
        .allocate_record(
            ObjectId { object_index: 3 },
            7,
            ObjectKind::Array,
            0,
            8,
            &ObjectPayload::Array(vec![ObjectValue::I32(1), ObjectValue::I32(2)]),
        )
        .unwrap();

    assert_eq!(
        heap.trace_descriptor(handle).unwrap(),
        object_heap::TraceDescriptor::Array(object_heap::TraceArrayDescriptor {
            element_kind: object_heap::TraceValueKind::Scalar,
            length: 2,
        })
    );
}

#[test]
fn object_table_reports_embedded_refs_from_current_record() {
    let mut objects = ObjectTable::default();
    let first = ObjectId { object_index: 8 };
    let second = ObjectId { object_index: 9 };
    let object = objects
        .allocate_struct(vec![
            ObjectValue::I32(1),
            ObjectValue::Ref(Some(first)),
            ObjectValue::Ref(None),
        ])
        .unwrap();

    assert_eq!(objects.trace_object_ids(object).unwrap(), vec![first]);

    objects
        .update_payload(
            object,
            ObjectPayload::Struct(vec![
                ObjectValue::Ref(Some(second)),
                ObjectValue::I64(3),
                ObjectValue::Ref(Some(first)),
            ]),
        )
        .unwrap();

    assert_eq!(
        objects.trace_object_ids(object).unwrap(),
        vec![second, first]
    );
}

#[test]
fn persistent_default_struct_layout_tracing_falls_back_to_payload_refs() {
    let mut objects = ObjectTable::default();
    let first = ObjectId { object_index: 8 };
    let second = ObjectId { object_index: 9 };
    let object = objects
        .allocate_persistent_struct_for_gc_ref(
            0x401,
            vec![
                ObjectValue::I32(1),
                ObjectValue::Ref(Some(first)),
                ObjectValue::Ref(Some(second)),
            ],
        )
        .unwrap();

    assert_eq!(
        objects.trace_object_ids(object).unwrap(),
        vec![first, second]
    );
}

#[test]
fn persistent_default_array_layout_tracing_falls_back_to_payload_refs() {
    let mut objects = ObjectTable::default();
    let first = ObjectId { object_index: 18 };
    let second = ObjectId { object_index: 19 };
    let object = objects
        .allocate_persistent_array_for_gc_ref(
            0x402,
            vec![
                ObjectValue::Ref(None),
                ObjectValue::Ref(Some(first)),
                ObjectValue::I64(7),
                ObjectValue::Ref(Some(second)),
            ],
        )
        .unwrap();

    assert_eq!(
        objects.trace_object_ids(object).unwrap(),
        vec![first, second]
    );
}

#[test]
fn object_recovery_reference_graph_uses_layout_metadata_for_persistent_objects() {
    let mut recovered_type_layouts = TypeLayoutRegistry::default();
    recovered_type_layouts
        .insert(type_layout::PersistentTypeLayout::Struct {
            id: type_layout::TypeLayoutId::new(207).unwrap(),
            fingerprint: 0x5354_5255_4354_0207,
            body_size: 40,
            fields: vec![
                type_layout::StructTraceField {
                    field_index: 0,
                    field_offset: 0,
                    value_size: 8,
                    kind: type_layout::TraceSlotKind::Scalar,
                },
                type_layout::StructTraceField {
                    field_index: 1,
                    field_offset: 20,
                    value_size: 20,
                    kind: type_layout::TraceSlotKind::ObjectRef,
                },
            ],
        })
        .unwrap();

    let first = ObjectId { object_index: 8 };
    let second = ObjectId { object_index: 9 };
    let (winners, recovered_source) = synthetic_recovered_winners_for_test(|source| {
        vec![recovered_object_winner_for_test(
            source,
            41,
            3,
            ObjectKind::Struct as u16,
            207,
            encode_object_record_for_test(
                41,
                3,
                207,
                &ObjectPayload::Struct(vec![
                    ObjectValue::Ref(Some(first)),
                    ObjectValue::Ref(Some(second)),
                ]),
            )
            .unwrap(),
        )]
    });
    let mut rebuilt = ObjectTable::default();
    rebuilt
        .rebuild_from_recovery_with_source_for_test(
            &recovered_type_layouts,
            &winners,
            recovered_source.clone(),
        )
        .unwrap();

    let object = ObjectId { object_index: 41 };
    assert_eq!(
        rebuilt.payload(object).unwrap(),
        ObjectPayload::Struct(vec![
            ObjectValue::Ref(Some(first)),
            ObjectValue::Ref(Some(second)),
        ])
    );
    assert_eq!(rebuilt.trace_object_ids(object).unwrap(), vec![second]);
}

#[test]
fn persistent_object_marker_marks_root_closure_and_reports_unreachable() {
    let mut objects = ObjectTable::default();
    let leaf = objects
        .allocate_persistent_struct_for_gc_ref(0x501, vec![ObjectValue::I32(3)])
        .unwrap();
    let child = objects
        .allocate_persistent_struct_for_gc_ref(
            0x502,
            vec![ObjectValue::Ref(Some(leaf)), ObjectValue::I64(2)],
        )
        .unwrap();
    let root = objects
        .allocate_persistent_array_for_gc_ref(
            0x503,
            vec![ObjectValue::Ref(Some(child)), ObjectValue::I32(1)],
        )
        .unwrap();
    let unreachable = objects
        .allocate_persistent_struct_for_gc_ref(0x504, vec![ObjectValue::I32(9)])
        .unwrap();

    let report = PersistentObjectMarker::mark(&mut objects, [root]).unwrap();

    assert_eq!(report.reachable, object_set([root, child, leaf]));
    assert_eq!(report.unreachable_persistent, object_set([unreachable]));
    assert!(report.invalid_roots.is_empty());
    assert!(report.dangling_refs.is_empty());
}

#[test]
fn persistent_gc_migrated_linked_list_survives_incremental_collection() {
    let mut objects = ObjectTable::default();
    let list = allocate_persistent_linked_list_for_migrated_gc_test(&mut objects, 50, 0x900);
    let garbage = objects
        .allocate_persistent_struct_for_gc_ref(0x950, vec![ObjectValue::I32(950)])
        .unwrap();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::default();
    state.install_recovered_persistent_roots([list]).unwrap();

    state
        .persistent_gc_maintenance_step_for_test(&mut objects, PersistentGcBudget::objects(7))
        .unwrap();
    let report = state
        .finish_persistent_gc_cycle_and_sweep_for_test(&mut objects)
        .unwrap()
        .expect("maintenance cycle should have started");

    assert_eq!(persistent_linked_list_sum_for_test(&objects, list), 1225);
    assert!(report.mark.reachable.contains(&list));
    assert_eq!(report.mark.reachable.len(), 50);
    assert_eq!(report.sweep.removed_objects, vec![garbage]);
    assert!(objects.live_slot(garbage).is_err());
}

#[test]
fn persistent_gc_migrated_deep_struct_chain_survives_maintenance_steps() {
    let mut objects = ObjectTable::default();
    let chain = allocate_persistent_linked_list_for_migrated_gc_test(&mut objects, 16, 0x960);
    let garbage = objects
        .allocate_persistent_struct_for_gc_ref(0x980, vec![ObjectValue::I32(980)])
        .unwrap();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::default();
    state.install_recovered_persistent_roots([chain]).unwrap();

    for _ in 0..8 {
        state
            .persistent_gc_maintenance_step_for_test(&mut objects, PersistentGcBudget::objects(1))
            .unwrap();
    }

    let report = state
        .finish_persistent_gc_cycle_and_sweep_for_test(&mut objects)
        .unwrap()
        .expect("maintenance cycle should have started");

    assert_eq!(persistent_linked_list_sum_for_test(&objects, chain), 120);
    assert_eq!(report.mark.reachable.len(), 16);
    assert_eq!(report.sweep.removed_objects, vec![garbage]);
    assert!(objects.live_slot(garbage).is_err());
}

#[test]
fn persistent_gc_migrated_binary_tree_marks_complete_closure() {
    let mut objects = ObjectTable::default();
    let mut next_gc_ref = 0x990;
    let tree =
        allocate_persistent_binary_tree_for_migrated_gc_test(&mut objects, 5, 1, &mut next_gc_ref)
            .unwrap();
    let garbage = objects
        .allocate_persistent_struct_for_gc_ref(0x9c0, vec![ObjectValue::I32(404)])
        .unwrap();

    let mark = PersistentObjectMarker::mark(&mut objects, [tree]).unwrap();

    assert_eq!(
        persistent_binary_tree_sum_for_test(&objects, Some(tree)),
        496
    );
    assert_eq!(mark.reachable.len(), 31);
    assert!(mark.reachable.contains(&tree));
    assert_eq!(mark.unreachable_persistent, object_set([garbage]));
    assert!(mark.invalid_roots.is_empty());
    assert!(mark.dangling_refs.is_empty());
}

#[test]
fn persistent_gc_migrated_array_refs_trace_live_elements_only() {
    let mut objects = ObjectTable::default();
    let first = objects
        .allocate_persistent_struct_for_gc_ref(0x9d0, vec![ObjectValue::I32(1)])
        .unwrap();
    let second = objects
        .allocate_persistent_struct_for_gc_ref(0x9d1, vec![ObjectValue::I32(2)])
        .unwrap();
    let garbage = objects
        .allocate_persistent_struct_for_gc_ref(0x9d2, vec![ObjectValue::I32(3)])
        .unwrap();
    let root = objects
        .allocate_persistent_array_for_gc_ref(
            0x9d3,
            vec![
                ObjectValue::I32(10),
                ObjectValue::Ref(None),
                ObjectValue::Ref(Some(first)),
                ObjectValue::I64(20),
                ObjectValue::Ref(Some(second)),
            ],
        )
        .unwrap();

    let mark = PersistentObjectMarker::mark(&mut objects, [root]).unwrap();

    assert_eq!(mark.reachable, object_set([root, first, second]));
    assert_eq!(mark.unreachable_persistent, object_set([garbage]));
    assert!(mark.invalid_roots.is_empty());
    assert!(mark.dangling_refs.is_empty());
}

#[test]
fn persistent_gc_migrated_pressure_sweeps_unrooted_objects() {
    let mut objects = ObjectTable::default();
    let mut roots = Vec::new();
    let mut garbage = Vec::new();
    for index in 0..128u32 {
        let object = objects
            .allocate_persistent_struct_for_gc_ref(
                0xa00 + index,
                vec![ObjectValue::I32(i32::try_from(index).unwrap())],
            )
            .unwrap();
        if index % 4 == 0 {
            roots.push(object);
        } else {
            garbage.push(object);
        }
    }

    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::default();
    state
        .install_recovered_persistent_roots(roots.iter().copied())
        .unwrap();

    let report = state
        .persistent_mark_sweep_collect_for_test(&mut objects)
        .unwrap();

    assert_eq!(
        report
            .sweep
            .retained_objects
            .iter()
            .copied()
            .collect::<BTreeSet<_>>(),
        roots.iter().copied().collect::<BTreeSet<_>>()
    );
    assert_eq!(report.sweep.removed_objects, garbage);
    assert_eq!(objects.live_count(), roots.len());
}

#[test]
fn file_backed_persistent_gc_migrated_graph_recovers_only_reachable() {
    let dir = tempfile::tempdir().unwrap();
    let tx_log_path = dir.path().join("persistent-gc-migrated-graph.bin");
    let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64).unwrap();
    let mut state = TransactionState::new_for_test_with_durable_log(
        TransactionId::from_raw(0xa80),
        durable_log,
    );
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut objects = ObjectTable::default();
    let leaf = objects
        .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
            0xa800,
            0xa80,
            1,
            vec![ObjectValue::I32(7)],
        )
        .unwrap();
    let root = objects
        .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
            0xa801,
            0xa80,
            2,
            vec![ObjectValue::Ref(Some(leaf)), ObjectValue::I32(11)],
        )
        .unwrap();
    let garbage = objects
        .allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
            0xa802,
            0xa80,
            3,
            vec![ObjectValue::I32(404)],
        )
        .unwrap();

    state.acquire_object_write(&mut objects, leaf).unwrap();
    state
        .stage_struct_field(&mut objects, leaf, 0, ObjectValue::I32(70))
        .unwrap();
    state.acquire_object_write(&mut objects, root).unwrap();
    state
        .stage_struct_field(&mut objects, root, 1, ObjectValue::I32(110))
        .unwrap();
    state.acquire_object_write(&mut objects, garbage).unwrap();
    state
        .stage_struct_field(&mut objects, garbage, 0, ObjectValue::I32(405))
        .unwrap();
    state
        .stage_global(0, GlobalSnapshot::GcRef(0xa801))
        .unwrap();
    commit_active_file_backed_publications_for_test(0xa80, &mut objects, &mut state).unwrap();
    drop(state);

    let (recovered, object_winners) =
        inspect_file_backed_object_publications_for_test(&tx_log_path).unwrap();
    let mut rebuilt = ObjectTable::default();
    let report = rebuilt
        .rebuild_reachable_from_recovery_with_source_for_test(
            &recovered.type_layouts,
            &object_winners,
            &recovered.root_object_ids,
            recovered_mapped_source_for_test(&recovered),
        )
        .unwrap();

    let reachable = recovered.materialize_reachable_objects().unwrap();
    assert_eq!(
        reachable
            .iter()
            .map(|w| ObjectId {
                object_index: w.object_id
            })
            .collect::<BTreeSet<_>>(),
        object_set([root, leaf])
    );
    assert_eq!(report.mark.reachable, object_set([root, leaf]));
    assert_eq!(report.mark.unreachable_persistent, object_set([garbage]));
    assert_eq!(
        rebuilt.payload(root).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::Ref(Some(leaf)), ObjectValue::I32(110)])
    );
    assert_eq!(
        rebuilt.payload(leaf).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(70)])
    );
    assert!(rebuilt.payload(garbage).is_err());
}

#[test]
fn persistent_object_marker_budgeted_state_tracks_partial_progress() {
    let mut objects = ObjectTable::default();
    let leaf = objects
        .allocate_persistent_struct_for_gc_ref(0x505, vec![ObjectValue::I32(5)])
        .unwrap();
    let child = objects
        .allocate_persistent_struct_for_gc_ref(0x506, vec![ObjectValue::Ref(Some(leaf))])
        .unwrap();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x507, vec![ObjectValue::Ref(Some(child))])
        .unwrap();
    let unreachable = objects
        .allocate_persistent_struct_for_gc_ref(0x508, vec![ObjectValue::I32(8)])
        .unwrap();

    let mut state = PersistentGcState::new(&mut objects, [root]).unwrap();

    assert_eq!(
        state
            .mark_step(&mut objects, PersistentGcBudget::objects(1))
            .unwrap(),
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 1,
        }
    );
    assert!(!state.is_complete());

    assert_eq!(
        state
            .mark_step(&mut objects, PersistentGcBudget::objects(1))
            .unwrap(),
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 1,
        }
    );
    assert!(!state.is_complete());

    assert_eq!(
        state
            .mark_step(&mut objects, PersistentGcBudget::objects(1))
            .unwrap(),
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 0,
        }
    );
    assert!(state.is_complete());

    let report = state.into_report(&objects).unwrap();

    assert_eq!(report.reachable, object_set([root, child, leaf]));
    assert_eq!(report.unreachable_persistent, object_set([unreachable]));
    assert!(report.invalid_roots.is_empty());
    assert!(report.dangling_refs.is_empty());
}

#[test]
fn persistent_gc_commit_barrier_enqueues_new_root() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x540, vec![ObjectValue::I32(4)])
        .unwrap();

    let delta = {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut state = TransactionState::new_for_test(TransactionId::from_raw(540));
        state.stage_global(0, GlobalSnapshot::GcRef(0x540)).unwrap();
        state.persistent_gc_commit_delta(&objects, &[]).unwrap()
    };

    assert_eq!(
        delta,
        PersistentGcCommitDelta {
            new_roots: object_set([root]),
            edges: BTreeSet::new(),
            invalidates_reachable_cache: true,
        }
    );

    let mut state = PersistentGcState::new(&mut objects, []).unwrap();
    assert_eq!(
        state
            .observe_commit_delta(&mut objects, &delta, PersistentGcBudget::objects(1))
            .unwrap(),
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 0,
        }
    );
    assert!(state.is_complete());
    assert_eq!(
        state.into_report(&objects).unwrap().reachable,
        object_set([root])
    );
}

#[test]
fn persistent_root_index_tracks_committed_global_root() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x590, vec![ObjectValue::I32(9)])
        .unwrap();

    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(590));
    state.stage_global(0, GlobalSnapshot::GcRef(0x590)).unwrap();

    let delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();

    state.complete_commit().unwrap();
    state
        .apply_committed_persistent_root_delta_for_test(delta)
        .unwrap();

    assert_eq!(state.persistent_root_ids_for_test(), object_set([root]));
}

#[test]
fn committed_persistent_root_is_visible_to_another_store_using_same_region_runtime() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x597, vec![ObjectValue::I32(16)])
        .unwrap();

    let runtime = TransactionRegionRuntime::new_for_test();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();

    let mut publisher = TransactionState::new_for_test(TransactionId::from_raw(597));
    publisher.shared_region_runtime = Some(runtime.clone());
    publisher
        .stage_global(0, GlobalSnapshot::GcRef(0x597))
        .unwrap();
    let delta = publisher
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    publisher.persistent_root_publications(&delta).unwrap();
    publisher
        .complete_commit_with_persistent_root_delta_for_test(delta)
        .unwrap();

    let observer = TransactionState {
        shared_region_runtime: Some(runtime.clone()),
        ..TransactionState::default()
    };
    assert_eq!(observer.persistent_root_ids_for_test(), object_set([root]));
    assert_eq!(
        runtime.persistent_root_ids_for_test().unwrap(),
        object_set([root])
    );
}

#[test]
fn persistent_root_publication_versions_are_shared_across_states_using_same_region_runtime() {
    let mut objects = ObjectTable::default();
    objects
        .allocate_persistent_struct_for_gc_ref(0x598, vec![ObjectValue::I32(17)])
        .unwrap();
    objects
        .allocate_persistent_struct_for_gc_ref(0x599, vec![ObjectValue::I32(18)])
        .unwrap();

    let runtime = TransactionRegionRuntime::new_for_test();
    let root_key = PersistentRootKey::Global {
        instance: None,
        global_index: 0,
    };
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();

    let mut first = TransactionState::new_for_test(TransactionId::from_raw(598));
    first.shared_region_runtime = Some(runtime.clone());
    first.stage_global(0, GlobalSnapshot::GcRef(0x598)).unwrap();
    let first_delta = first
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    let first_publications = first.persistent_root_publications(&first_delta).unwrap();
    assert_eq!(first_publications[0].version, 1);
    first
        .complete_commit_with_persistent_root_delta_for_test(first_delta)
        .unwrap();

    let mut second = TransactionState::new_for_test(TransactionId::from_raw(599));
    second.shared_region_runtime = Some(runtime.clone());
    second
        .stage_global(0, GlobalSnapshot::GcRef(0x599))
        .unwrap();
    let second_delta = second
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    let second_publications = second.persistent_root_publications(&second_delta).unwrap();
    assert_eq!(second_publications[0].version, 2);
    assert_eq!(
        runtime.persistent_root_version_for_test(root_key).unwrap(),
        Some(2)
    );
}

#[test]
fn shared_region_runtime_reserves_distinct_root_versions_before_either_state_applies() {
    let runtime = TransactionRegionRuntime::new_for_test();
    let root_key = PersistentRootKey::Global {
        instance: None,
        global_index: 0,
    };
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let first_delta = state::PersistentRootDelta {
        roots: BTreeMap::from([(root_key, object_set([ObjectId { object_index: 91 }]))]),
    };
    let second_delta = state::PersistentRootDelta {
        roots: BTreeMap::from([(root_key, object_set([ObjectId { object_index: 92 }]))]),
    };

    let mut first = TransactionState::new_for_test(TransactionId::from_raw(602));
    first.shared_region_runtime = Some(runtime.clone());
    let first_publications = first.persistent_root_publications(&first_delta).unwrap();

    let mut second = TransactionState::new_for_test(TransactionId::from_raw(603));
    second.shared_region_runtime = Some(runtime.clone());
    let second_publications = second.persistent_root_publications(&second_delta).unwrap();

    assert_eq!(first_publications[0].version, 1);
    assert_eq!(second_publications[0].version, 2);
    assert_ne!(
        first_publications[0].version,
        second_publications[0].version
    );
    assert_eq!(
        runtime.persistent_root_version_for_test(root_key).unwrap(),
        Some(2)
    );
}

#[test]
fn shared_region_runtime_applies_committed_roots_before_transaction_authority_is_released() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x59d, vec![ObjectValue::I32(22)])
        .unwrap();

    let runtime = TransactionRegionRuntime::new_for_test();
    let transaction = TransactionId::from_raw(604);
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();

    let mut state = TransactionState::new_for_test(transaction);
    state.shared_region_runtime = Some(runtime.clone());
    state.stage_global(0, GlobalSnapshot::GcRef(0x59d)).unwrap();
    let delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    state.persistent_root_publications(&delta).unwrap();
    state.begin_terminal_commit().unwrap();
    state
        .commit_shared_persistent_root_delta_before_complete_commit(delta)
        .unwrap();

    let observer = TransactionState {
        shared_region_runtime: Some(runtime.clone()),
        ..TransactionState::default()
    };
    assert_eq!(observer.persistent_root_ids_for_test(), object_set([root]));
    assert_eq!(state.active, Some(transaction));
    assert!(state.terminal_commit_active);
    assert!(
        runtime
            .transaction_is_terminal_commit_for_test(transaction)
            .unwrap()
    );

    state.clear_active().unwrap();
}

#[test]
fn shared_root_apply_failure_after_lp_quarantines_without_aborting_allocations() {
    clear_current_thread_transaction_for_test();

    let runtime = TransactionRegionRuntime::new_for_test();
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x59e, vec![ObjectValue::I32(22)])
        .unwrap();

    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let transaction = TransactionId::from_raw(605);
    let mut state = TransactionState::new_for_test(transaction);
    state.shared_region_runtime = Some(runtime.clone());
    state.record_allocated_object(object).unwrap();
    state.acquire_object_write(&mut objects, object).unwrap();
    state
        .stage_struct_field(&mut objects, object, 0, ObjectValue::I32(23))
        .unwrap();
    state.stage_global(0, GlobalSnapshot::GcRef(0x59e)).unwrap();

    let mut publications = Vec::new();
    state
        .commit_object_payloads_into(&mut objects, &mut publications)
        .unwrap();
    let delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    publications.extend(state.persistent_root_publications(&delta).unwrap());

    let (stream_id, txid) = state.prepare_publication_for_test().unwrap();
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    assert_eq!((publication_stream, publication_txid), (stream_id, txid));
    let markers = state
        .publish_object_publications_before_commit_with_markers(
            publication_stream,
            publication_txid,
            &objects,
            &publications,
        )
        .unwrap();
    let marker = markers.last().copied().unwrap();
    let (publication_stream, publication_txid) = state.prepare_publication_for_test().unwrap();
    assert_eq!((publication_stream, publication_txid), (stream_id, txid));
    state
        .publish_commit_lp(publication_stream, publication_txid, marker)
        .unwrap();
    state.begin_terminal_commit().unwrap();

    runtime.fail_apply_persistent_root_delta_once_for_test();
    let error = state
        .complete_commit_with_persistent_root_delta_for_test(delta)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("injected shared persistent root apply failure"),
        "{error:?}"
    );

    // An accepted commit with missing runtime roots is not an ordinary abort
    // or a completed installation. Keep ownership until recovery can reconcile.
    assert!(state.publication_requires_recovery());
    assert!(!state.can_collect_volatile_objects());
    assert!(
        state
            .finish_committed_cleanup_after_durable_commit_error_for_test()
            .is_err()
    );
    assert_eq!(state.active_transaction(), Some(transaction));
    assert!(state.terminal_commit_active);
    assert_eq!(current_thread_transaction_for_test(), None);
    assert_eq!(state.allocated_object_count_for_test(), 1);
    assert!(
        objects.payload(object).is_ok(),
        "committed allocation was freed"
    );
    assert_eq!(
        runtime.persistent_root_ids_for_test().unwrap(),
        object_set([])
    );

    clear_current_thread_transaction_for_test();
}

#[test]
fn shared_root_apply_failure_can_retry_with_original_reserved_version() {
    let runtime = TransactionRegionRuntime::new_for_test();
    let root_key = PersistentRootKey::Global {
        instance: None,
        global_index: 0,
    };
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x59f, vec![ObjectValue::I32(24)])
        .unwrap();

    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(606));
    state.shared_region_runtime = Some(runtime.clone());
    state.stage_global(0, GlobalSnapshot::GcRef(0x59f)).unwrap();
    let delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    let publications = state.persistent_root_publications(&delta).unwrap();
    assert_eq!(publications[0].version, 1);

    state.begin_terminal_commit().unwrap();
    runtime.fail_apply_persistent_root_delta_once_for_test();
    let error = state
        .commit_shared_persistent_root_delta_before_complete_commit(delta.clone())
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("injected shared persistent root apply failure"),
        "{error:?}"
    );

    state
        .commit_shared_persistent_root_delta_before_complete_commit(delta)
        .unwrap();
    assert_eq!(
        runtime.persistent_root_ids_for_test().unwrap(),
        object_set([root])
    );
    assert_eq!(
        runtime.persistent_root_version_for_test(root_key).unwrap(),
        Some(1)
    );

    state.complete_commit().unwrap();
}

#[test]
fn shared_root_apply_ignores_stale_out_of_order_root_metadata() {
    let runtime = TransactionRegionRuntime::new_for_test();
    let root_key = PersistentRootKey::Global {
        instance: None,
        global_index: 0,
    };
    let first_root = ObjectId { object_index: 93 };
    let second_root = ObjectId { object_index: 94 };
    let first_delta = state::PersistentRootDelta {
        roots: BTreeMap::from([(root_key, object_set([first_root]))]),
    };
    let second_delta = state::PersistentRootDelta {
        roots: BTreeMap::from([(root_key, object_set([second_root]))]),
    };

    let _cleanup = clear_current_thread_transaction_on_drop_for_test();

    let mut first = TransactionState::new_for_test(TransactionId::from_raw(607));
    first.shared_region_runtime = Some(runtime.clone());
    let first_publications = first.persistent_root_publications(&first_delta).unwrap();
    assert_eq!(first_publications[0].version, 1);

    let mut second = TransactionState::new_for_test(TransactionId::from_raw(608));
    second.shared_region_runtime = Some(runtime.clone());
    let second_publications = second.persistent_root_publications(&second_delta).unwrap();
    assert_eq!(second_publications[0].version, 2);

    replace_current_thread_transaction(Some(TransactionId::from_raw(608)));
    second.begin_terminal_commit().unwrap();
    second
        .commit_shared_persistent_root_delta_before_complete_commit(second_delta)
        .unwrap();
    assert_eq!(
        runtime.persistent_root_ids_for_test().unwrap(),
        object_set([second_root])
    );
    assert_eq!(
        runtime.persistent_root_version_for_test(root_key).unwrap(),
        Some(2)
    );

    replace_current_thread_transaction(Some(TransactionId::from_raw(607)));
    first.begin_terminal_commit().unwrap();
    first
        .commit_shared_persistent_root_delta_before_complete_commit(first_delta)
        .unwrap();
    assert_eq!(
        runtime.persistent_root_ids_for_test().unwrap(),
        object_set([second_root])
    );
    assert_eq!(
        runtime.persistent_root_version_for_test(root_key).unwrap(),
        Some(2)
    );

    replace_current_thread_transaction(Some(TransactionId::from_raw(608)));
    second.complete_commit().unwrap();
    replace_current_thread_transaction(Some(TransactionId::from_raw(607)));
    first.complete_commit().unwrap();
}

#[test]
fn shared_region_runtime_root_ids_change_when_roots_are_removed() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x59a, vec![ObjectValue::I32(19)])
        .unwrap();

    let runtime = TransactionRegionRuntime::new_for_test();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();

    let mut installer = TransactionState::new_for_test(TransactionId::from_raw(600));
    installer.shared_region_runtime = Some(runtime.clone());
    installer
        .stage_global(0, GlobalSnapshot::GcRef(0x59a))
        .unwrap();
    let install_delta = installer
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    installer
        .persistent_root_publications(&install_delta)
        .unwrap();
    installer
        .complete_commit_with_persistent_root_delta_for_test(install_delta)
        .unwrap();
    assert_eq!(
        runtime.persistent_root_ids_for_test().unwrap(),
        object_set([root])
    );

    let mut remover = TransactionState::new_for_test(TransactionId::from_raw(601));
    remover.shared_region_runtime = Some(runtime.clone());
    remover.stage_global(0, GlobalSnapshot::I32(0)).unwrap();
    let removal_delta = remover
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    remover
        .persistent_root_publications(&removal_delta)
        .unwrap();
    remover
        .complete_commit_with_persistent_root_delta_for_test(removal_delta)
        .unwrap();

    let observer = TransactionState {
        shared_region_runtime: Some(runtime.clone()),
        ..TransactionState::default()
    };
    assert_eq!(observer.persistent_root_ids_for_test(), object_set([]));
    assert_eq!(
        runtime.persistent_root_ids_for_test().unwrap(),
        object_set([])
    );
}

#[test]
fn shared_region_runtime_keeps_live_bridge_maps_store_local() {
    let runtime = TransactionRegionRuntime::new_for_test();
    let mut first_state = TransactionState::default();
    first_state.shared_region_runtime = Some(runtime.clone());
    let mut second_state = TransactionState::default();
    second_state.shared_region_runtime = Some(runtime);

    let mut first_objects = ObjectTable::default();
    let second_objects = ObjectTable::default();
    let object = ObjectId { object_index: 88 };

    first_objects
        .live_bridge_gc_refs_to_objects
        .insert(0x88, object);
    first_objects
        .object_to_live_bridge_gc_ref
        .insert(object, 0x88);
    first_objects
        .transaction_ref_handles_to_objects
        .insert(0x180, object);
    first_objects
        .objects_to_transaction_ref_handles
        .insert(object, 0x180);

    assert_eq!(
        first_objects.live_bridge_gc_refs_to_objects.get(&0x88),
        Some(&object)
    );
    assert_eq!(
        second_objects.live_bridge_gc_refs_to_objects.get(&0x88),
        None
    );
    assert_eq!(
        first_objects.object_to_live_bridge_gc_ref.get(&object),
        Some(&0x88)
    );
    assert_eq!(
        second_objects.object_to_live_bridge_gc_ref.get(&object),
        None
    );
    assert_eq!(
        first_objects.transaction_ref_handles_to_objects.get(&0x180),
        Some(&object)
    );
    assert_eq!(
        second_objects
            .transaction_ref_handles_to_objects
            .get(&0x180),
        None
    );
    assert_eq!(
        first_objects
            .objects_to_transaction_ref_handles
            .get(&object),
        Some(&0x180)
    );
    assert_eq!(
        second_objects
            .objects_to_transaction_ref_handles
            .get(&object),
        None
    );
}

#[test]
fn persistent_root_index_removes_global_root_on_non_ref_commit() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x591, vec![ObjectValue::I32(10)])
        .unwrap();

    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(591));
    state.stage_global(0, GlobalSnapshot::GcRef(0x591)).unwrap();
    let install_delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    state.complete_commit().unwrap();
    state
        .apply_committed_persistent_root_delta_for_test(install_delta)
        .unwrap();
    assert_eq!(state.persistent_root_ids_for_test(), object_set([root]));

    state.begin().unwrap();
    state.stage_global(0, GlobalSnapshot::I32(0)).unwrap();
    let removal_delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    state.complete_commit().unwrap();
    state
        .apply_committed_persistent_root_delta_for_test(removal_delta)
        .unwrap();

    assert_eq!(state.persistent_root_ids_for_test(), object_set([]));
}

#[test]
fn persistent_root_index_tracks_table_element_roots() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x592, vec![ObjectValue::I32(11)])
        .unwrap();

    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(592));
    state
        .stage_table_element_owned(None, 3, 0, TableElementSnapshot::GcRef(0x592))
        .unwrap();
    state
        .stage_table_element_owned(None, 3, 1, TableElementSnapshot::GcRef(0))
        .unwrap();

    let delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();

    state.complete_commit().unwrap();
    state
        .apply_committed_persistent_root_delta_for_test(delta)
        .unwrap();

    assert_eq!(state.persistent_root_ids_for_test(), object_set([root]));
}

#[test]
fn persistent_root_index_preserves_untouched_table_root_on_partial_update() {
    let mut objects = ObjectTable::default();
    let root0 = objects
        .allocate_persistent_struct_for_gc_ref(0x593, vec![ObjectValue::I32(12)])
        .unwrap();
    let root1 = objects
        .allocate_persistent_struct_for_gc_ref(0x594, vec![ObjectValue::I32(13)])
        .unwrap();

    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(593));
    state
        .stage_table_element_owned(None, 3, 0, TableElementSnapshot::GcRef(0x593))
        .unwrap();
    state
        .stage_table_element_owned(None, 3, 1, TableElementSnapshot::GcRef(0x594))
        .unwrap();
    let install_delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    state.complete_commit().unwrap();
    state
        .apply_committed_persistent_root_delta_for_test(install_delta)
        .unwrap();
    assert_eq!(
        state.persistent_root_ids_for_test(),
        object_set([root0, root1])
    );

    state.begin().unwrap();
    state
        .stage_table_element_owned(None, 3, 0, TableElementSnapshot::GcRef(0))
        .unwrap();
    let partial_update_delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    state.complete_commit().unwrap();
    state
        .apply_committed_persistent_root_delta_for_test(partial_update_delta)
        .unwrap();

    assert_eq!(state.persistent_root_ids_for_test(), object_set([root1]));
}

#[test]
fn persistent_root_index_requires_inactive_state_for_apply() {
    let mut objects = ObjectTable::default();
    objects
        .allocate_persistent_struct_for_gc_ref(0x595, vec![ObjectValue::I32(14)])
        .unwrap();

    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(595));
    state.stage_global(0, GlobalSnapshot::GcRef(0x595)).unwrap();
    let delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();

    let err = state
        .apply_committed_persistent_root_delta_for_test(delta)
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "committed persistent root delta can only be applied after complete_commit"
    );
}

#[test]
fn persistent_root_index_reports_version_overflow() {
    let mut objects = ObjectTable::default();
    objects
        .allocate_persistent_struct_for_gc_ref(0x596, vec![ObjectValue::I32(15)])
        .unwrap();

    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(596));
    state.stage_global(0, GlobalSnapshot::GcRef(0x596)).unwrap();
    let delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    state.complete_commit().unwrap();
    state.persistent_root_versions.insert(
        PersistentRootKey::Global {
            instance: None,
            global_index: 0,
        },
        u32::MAX,
    );

    let err = state
        .apply_committed_persistent_root_delta_for_test(delta)
        .unwrap_err();
    assert_eq!(err.to_string(), "persistent root version overflow");
}

#[test]
fn transaction_state_persistent_mark_sweep_uses_committed_roots() {
    let mut objects = ObjectTable::default();
    let child = objects
        .allocate_persistent_struct_for_gc_ref(0x660, vec![ObjectValue::I32(3)])
        .unwrap();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x661, vec![ObjectValue::Ref(Some(child))])
        .unwrap();
    let garbage = objects
        .allocate_persistent_struct_for_gc_ref(0x662, vec![ObjectValue::I32(4)])
        .unwrap();

    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(0x660));
    state.stage_global(0, GlobalSnapshot::GcRef(0x661)).unwrap();
    let delta = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    state.complete_commit().unwrap();
    state
        .apply_committed_persistent_root_delta_for_test(delta)
        .unwrap();

    let report = state
        .persistent_mark_sweep_collect_for_test(&mut objects)
        .unwrap();

    assert_eq!(report.mark.reachable, object_set([root, child]));
    assert_eq!(
        report
            .sweep
            .retained_objects
            .iter()
            .copied()
            .collect::<BTreeSet<_>>(),
        object_set([root, child])
    );
    assert_eq!(report.sweep.removed_objects, vec![garbage]);
    assert!(objects.live_slot(root).is_ok());
    assert!(objects.live_slot(child).is_ok());
    assert!(objects.live_slot(garbage).is_err());
}

#[test]
fn persistent_gc_does_not_consider_aborted_transaction_local_object_persistent() {
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(0x680));
    let persistent_child = objects
        .allocate_persistent_struct_for_gc_ref(0x680, vec![ObjectValue::I32(7)])
        .unwrap();
    let local = objects
        .allocate_struct(vec![ObjectValue::Ref(Some(persistent_child))])
        .unwrap();

    state.abort().unwrap();

    let report = objects
        .persistent_mark_sweep_from_roots_uncoordinated_for_test([])
        .unwrap();
    assert!(report.mark.reachable.is_empty());
    assert_eq!(
        report.mark.unreachable_persistent,
        object_set([persistent_child])
    );
    assert_eq!(report.sweep.removed_objects, vec![persistent_child]);
    assert!(objects.live_slot(persistent_child).is_err());
    assert!(objects.live_slot(local).is_ok());
}

#[test]
fn persistent_gc_collects_committed_object_only_after_root_is_removed() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x681, vec![ObjectValue::I32(8)])
        .unwrap();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(0x681));
    state.stage_global(0, GlobalSnapshot::GcRef(0x681)).unwrap();
    let install = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    state.complete_commit().unwrap();
    state
        .apply_committed_persistent_root_delta_for_test(install)
        .unwrap();

    let first = state
        .persistent_mark_sweep_collect_for_test(&mut objects)
        .unwrap();
    assert_eq!(first.sweep.retained_objects, vec![root]);

    state.begin().unwrap();
    state.stage_global(0, GlobalSnapshot::I32(0)).unwrap();
    let removal = state
        .staged_persistent_root_delta_for_test(&objects)
        .unwrap();
    state.complete_commit().unwrap();
    state
        .apply_committed_persistent_root_delta_for_test(removal)
        .unwrap();

    let second = state
        .persistent_mark_sweep_collect_for_test(&mut objects)
        .unwrap();
    assert_eq!(second.sweep.removed_objects, vec![root]);
    assert!(objects.live_slot(root).is_err());
}

#[test]
fn transaction_state_persistent_mark_sweep_rejects_active_transaction() {
    let mut objects = ObjectTable::default();
    objects
        .allocate_persistent_struct_for_gc_ref(0x663, vec![ObjectValue::I32(5)])
        .unwrap();

    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(0x663));

    let err = state
        .persistent_mark_sweep_collect_for_test(&mut objects)
        .unwrap_err();

    assert!(
        err.to_string()
            .contains("persistent object marker cannot run while a transaction is active"),
        "{err:?}"
    );
}

#[test]
fn transaction_state_persistent_mark_sweep_rejects_suspended_transaction() {
    clear_current_thread_transaction_for_test();
    let mut objects = ObjectTable::default();
    let live = objects
        .allocate_persistent_struct_for_gc_ref(0x664, vec![ObjectValue::I32(6)])
        .unwrap();
    let mut state = TransactionState::default();
    let transaction = TransactionId::from_raw(0x664);

    assert_eq!(state.enter_transaction(transaction).unwrap(), None);
    state.restore_transaction(None).unwrap();
    assert!(state.transaction_is_open(transaction));

    let err = state
        .persistent_mark_sweep_collect_for_test(&mut objects)
        .unwrap_err();

    assert!(
        err.to_string()
            .contains("persistent object marker cannot run while a transaction is active"),
        "{err:?}"
    );
    assert!(objects.live_slot(live).is_ok());
}

#[test]
fn persistent_root_recovery_installs_root_index_for_gc() {
    clear_current_thread_transaction_for_test();
    let mut state = TransactionState::default();

    state
        .install_recovered_persistent_roots([ObjectId { object_index: 41 }])
        .unwrap();

    assert_eq!(
        state.persistent_root_ids_for_test(),
        object_set([ObjectId { object_index: 41 }])
    );
}

#[test]
fn persistent_gc_after_commit_observer_stores_marker_progress() {
    let mut objects = ObjectTable::default();
    let child = objects
        .allocate_persistent_struct_for_gc_ref(0x560, vec![ObjectValue::I32(6)])
        .unwrap();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x561, vec![ObjectValue::Ref(Some(child))])
        .unwrap();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(560));
    state.stage_global(0, GlobalSnapshot::GcRef(0x561)).unwrap();
    let delta = state.persistent_gc_commit_delta(&objects, &[]).unwrap();
    assert_eq!(delta.new_roots, object_set([root]));
    let root_delta = state.staged_persistent_root_delta_for_test(&objects).unwrap();

    state
        .complete_commit_with_persistent_root_delta_for_test(root_delta)
        .unwrap();

    // The commit brought a root, which invalidates the mark: the commit
    // leaves the restart to the next GC step.
    assert_eq!(
        state
            .observe_persistent_gc_commit_delta_after_commit(&mut objects, &delta)
            .unwrap(),
        PersistentGcStepReport::default()
    );
    assert_eq!(
        state
            .persistent_gc_state
            .as_ref()
            .and_then(PersistentGcState::pending_restart),
        Some(true)
    );
    // The step seeds from the committed roots, which hold the new root.
    assert_eq!(
        state
            .persistent_gc_maintenance_step_for_test(&mut objects, PersistentGcBudget::objects(1))
            .unwrap(),
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 1,
        }
    );
    // A commit that changes nothing the mark traced steps the seeded mark.
    assert_eq!(
        state
            .observe_persistent_gc_commit_delta_after_commit(
                &mut objects,
                &PersistentGcCommitDelta::default(),
            )
            .unwrap(),
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 0,
        }
    );
    assert_eq!(
        state
            .observe_persistent_gc_commit_delta_after_commit(
                &mut objects,
                &PersistentGcCommitDelta::default(),
            )
            .unwrap(),
        PersistentGcStepReport::default()
    );
}

#[test]
fn persistent_gc_maintenance_step_advances_read_heavy_cycle() {
    let mut objects = ObjectTable::default();
    let leaf = objects
        .allocate_persistent_struct_for_gc_ref(0x670, vec![ObjectValue::I32(1)])
        .unwrap();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x671, vec![ObjectValue::Ref(Some(leaf))])
        .unwrap();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::default();
    state.install_recovered_persistent_roots([root]).unwrap();

    let first = state
        .persistent_gc_maintenance_step_for_test(&mut objects, PersistentGcBudget::objects(1))
        .unwrap();
    let second = state
        .persistent_gc_maintenance_step_for_test(&mut objects, PersistentGcBudget::objects(1))
        .unwrap();

    assert_eq!(
        first,
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 1,
        }
    );
    assert_eq!(
        second,
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 0,
        }
    );
}

#[test]
fn persistent_gc_marks_latest_shared_object_records() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let tx_log_path = dir.path().join("persistent-gc-shared-latest.bin");
    let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64)?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();

    let mut publisher_objects = ObjectTable::default();
    let old_child = publisher_objects
        .allocate_persistent_struct_for_gc_ref(0x6761, vec![ObjectValue::I32(1)])?;
    let root = publisher_objects
        .allocate_persistent_struct_for_gc_ref(0x6762, vec![ObjectValue::Ref(Some(old_child))])?;
    let mut publisher_state = TransactionState::new_for_test_with_durable_log(
        TransactionId::from_raw(0x676),
        durable_log,
    );
    publisher_state.shared_region_runtime = Some(runtime.clone());
    publisher_state.acquire_object_write(&mut publisher_objects, old_child)?;
    publisher_state.stage_struct_field(
        &mut publisher_objects,
        old_child,
        0,
        ObjectValue::I32(1),
    )?;
    publisher_state.acquire_object_write(&mut publisher_objects, root)?;
    publisher_state.stage_struct_field(
        &mut publisher_objects,
        root,
        0,
        ObjectValue::Ref(Some(old_child)),
    )?;
    publisher_state.stage_global(0, GlobalSnapshot::GcRef(0x6762))?;
    commit_active_file_backed_publications_for_test(
        0x676,
        &mut publisher_objects,
        &mut publisher_state,
    )?;

    let mut observer_objects = ObjectTable::default();
    observer_objects.set_shared_region_runtime(Some(runtime.clone()));
    assert!(observer_objects.refresh_persistent_object_from_shared_directory(root)?);
    assert!(observer_objects.refresh_persistent_object_from_shared_directory(old_child)?);
    assert_eq!(
        observer_objects.payload(root)?,
        ObjectPayload::Struct(vec![ObjectValue::Ref(Some(old_child))])
    );

    let next_tx = publisher_state.begin_with_region_runtime(&runtime)?;
    let new_child = publisher_objects
        .allocate_persistent_struct_for_gc_ref(0x6763, vec![ObjectValue::I32(2)])?;
    publisher_state.acquire_object_write(&mut publisher_objects, new_child)?;
    publisher_state.stage_struct_field(
        &mut publisher_objects,
        new_child,
        0,
        ObjectValue::I32(2),
    )?;
    publisher_state.acquire_object_write(&mut publisher_objects, root)?;
    publisher_state.stage_struct_field(
        &mut publisher_objects,
        root,
        0,
        ObjectValue::Ref(Some(new_child)),
    )?;
    commit_active_file_backed_publications_for_test(
        u32::try_from(next_tx.as_raw())?,
        &mut publisher_objects,
        &mut publisher_state,
    )?;

    assert_eq!(
        observer_objects.payload(root)?,
        ObjectPayload::Struct(vec![ObjectValue::Ref(Some(old_child))])
    );
    assert!(observer_objects.live_slot(new_child).is_err());

    let mut observer_state = TransactionState {
        shared_region_runtime: Some(runtime.clone()),
        ..TransactionState::default()
    };
    let report = observer_state.persistent_mark_sweep_collect_for_test(&mut observer_objects)?;

    assert_eq!(report.mark.reachable, object_set([root, new_child]));
    assert_eq!(report.mark.unreachable_persistent, object_set([old_child]));
    assert_eq!(report.sweep.retained_objects, vec![root, new_child]);
    assert_eq!(report.sweep.removed_objects, vec![old_child]);
    assert_eq!(
        observer_objects.payload(root)?,
        ObjectPayload::Struct(vec![ObjectValue::Ref(Some(new_child))])
    );
    assert!(observer_objects.live_slot(old_child).is_err());
    Ok(())
}

#[test]
fn shared_incremental_persistent_gc_restarts_after_concurrent_commit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let tx_log_path = dir.path().join("shared-incremental-persistent-gc.bin");
    let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64)?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();

    let mut publisher_objects = ObjectTable::default();
    let old_child = publisher_objects
        .allocate_persistent_struct_for_gc_ref(0x6771, vec![ObjectValue::I32(1)])?;
    let root = publisher_objects
        .allocate_persistent_struct_for_gc_ref(0x6772, vec![ObjectValue::Ref(Some(old_child))])?;
    let mut publisher_state = TransactionState::new_for_test_with_durable_log(
        TransactionId::from_raw(0x677),
        durable_log,
    );
    publisher_state.shared_region_runtime = Some(runtime.clone());
    publisher_state.acquire_object_write(&mut publisher_objects, old_child)?;
    publisher_state.stage_struct_field(
        &mut publisher_objects,
        old_child,
        0,
        ObjectValue::I32(1),
    )?;
    publisher_state.acquire_object_write(&mut publisher_objects, root)?;
    publisher_state.stage_struct_field(
        &mut publisher_objects,
        root,
        0,
        ObjectValue::Ref(Some(old_child)),
    )?;
    publisher_state.stage_global(0, GlobalSnapshot::GcRef(0x6772))?;
    commit_active_file_backed_publications_for_test(
        0x677,
        &mut publisher_objects,
        &mut publisher_state,
    )?;

    let mut observer_objects = ObjectTable::default();
    observer_objects.set_shared_region_runtime(Some(runtime.clone()));
    assert!(observer_objects.refresh_persistent_object_from_shared_directory(root)?);
    assert!(observer_objects.refresh_persistent_object_from_shared_directory(old_child)?);

    let mut observer_state = TransactionState {
        shared_region_runtime: Some(runtime.clone()),
        ..TransactionState::default()
    };
    let first = observer_state.persistent_gc_maintenance_step_for_test(
        &mut observer_objects,
        PersistentGcBudget::objects(1),
    )?;
    assert_eq!(
        first,
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 1,
        }
    );
    assert_eq!(
        observer_state
            .persistent_gc_state
            .as_ref()
            .expect("incremental shared GC should retain in-progress mark state")
            .pending_object_count(),
        1
    );

    let next_tx = publisher_state.begin_with_region_runtime(&runtime)?;
    let new_child = publisher_objects
        .allocate_persistent_struct_for_gc_ref(0x6773, vec![ObjectValue::I32(2)])?;
    publisher_state.acquire_object_write(&mut publisher_objects, new_child)?;
    publisher_state.stage_struct_field(
        &mut publisher_objects,
        new_child,
        0,
        ObjectValue::I32(2),
    )?;
    publisher_state.acquire_object_write(&mut publisher_objects, root)?;
    publisher_state.stage_struct_field(
        &mut publisher_objects,
        root,
        0,
        ObjectValue::Ref(Some(new_child)),
    )?;
    commit_active_file_backed_publications_for_test(
        u32::try_from(next_tx.as_raw())?,
        &mut publisher_objects,
        &mut publisher_state,
    )?;

    assert_eq!(
        observer_objects.payload(root)?,
        ObjectPayload::Struct(vec![ObjectValue::Ref(Some(old_child))])
    );
    assert!(observer_objects.refresh_persistent_object_from_shared_directory(new_child)?);
    assert_eq!(
        observer_objects.payload(new_child)?,
        ObjectPayload::Struct(vec![ObjectValue::I32(2)])
    );

    let report = observer_state
        .finish_persistent_gc_cycle_and_sweep_for_test(&mut observer_objects)?
        .expect("maintenance cycle should exist");

    assert_eq!(report.mark.reachable, object_set([root, new_child]));
    assert_eq!(report.mark.unreachable_persistent, object_set([old_child]));
    assert_eq!(report.sweep.retained_objects, vec![root, new_child]);
    assert_eq!(report.sweep.removed_objects, vec![old_child]);
    assert_eq!(
        observer_objects.payload(root)?,
        ObjectPayload::Struct(vec![ObjectValue::Ref(Some(new_child))])
    );
    assert!(observer_objects.live_slot(old_child).is_err());
    assert!(observer_objects.live_slot(new_child).is_ok());
    Ok(())
}

#[test]
fn persistent_gc_finish_cycle_sweeps_unreachable_after_incremental_marking() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x672, vec![ObjectValue::I32(1)])
        .unwrap();
    let garbage = objects
        .allocate_persistent_struct_for_gc_ref(0x673, vec![ObjectValue::I32(2)])
        .unwrap();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::default();
    state.install_recovered_persistent_roots([root]).unwrap();

    state
        .persistent_gc_maintenance_step_for_test(&mut objects, PersistentGcBudget::objects(1))
        .unwrap();

    let report = state
        .finish_persistent_gc_cycle_and_sweep_for_test(&mut objects)
        .unwrap()
        .expect("maintenance cycle should exist");

    assert_eq!(report.mark.reachable, object_set([root]));
    assert_eq!(report.sweep.removed_objects, vec![garbage]);
    assert!(objects.live_slot(garbage).is_err());
}

#[test]
fn persistent_gc_maintenance_step_rejects_suspended_transaction() {
    clear_current_thread_transaction_for_test();
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x674, vec![ObjectValue::I32(1)])
        .unwrap();
    let mut state = TransactionState::default();
    let transaction = TransactionId::from_raw(0x674);
    state.install_recovered_persistent_roots([root]).unwrap();

    assert_eq!(state.enter_transaction(transaction).unwrap(), None);
    state.restore_transaction(None).unwrap();
    assert!(state.transaction_is_open(transaction));

    let err = state
        .persistent_gc_maintenance_step_for_test(&mut objects, PersistentGcBudget::objects(1))
        .unwrap_err();

    assert!(
        err.to_string().contains(
            "persistent object marker cannot run while a transaction is active or suspended"
        ),
        "{err:?}"
    );
}

#[test]
fn persistent_gc_finish_cycle_rejects_suspended_transaction() {
    clear_current_thread_transaction_for_test();
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x675, vec![ObjectValue::I32(1)])
        .unwrap();
    let mut state = TransactionState::default();
    let transaction = TransactionId::from_raw(0x675);
    state.install_recovered_persistent_roots([root]).unwrap();

    assert_eq!(state.enter_transaction(transaction).unwrap(), None);
    state.restore_transaction(None).unwrap();
    assert!(state.transaction_is_open(transaction));

    let err = state
        .finish_persistent_gc_cycle_and_sweep_for_test(&mut objects)
        .unwrap_err();

    assert!(
        err.to_string().contains(
            "persistent object marker cannot run while a transaction is active or suspended"
        ),
        "{err:?}"
    );
}

#[test]
fn persistent_gc_commit_sequence_observes_edges_only_after_commit() {
    let mut objects = ObjectTable::default();
    let child = objects
        .allocate_persistent_struct_for_gc_ref(0x570, vec![ObjectValue::I32(7)])
        .unwrap();
    let owner = objects
        .allocate_persistent_struct_for_gc_ref(0x571, vec![ObjectValue::Ref(None)])
        .unwrap();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x572, vec![ObjectValue::Ref(Some(owner))])
        .unwrap();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(570));

    state.stage_global(0, GlobalSnapshot::GcRef(0x572)).unwrap();
    let initial_delta = state.persistent_gc_commit_delta(&objects, &[]).unwrap();
    assert_eq!(initial_delta.new_roots, object_set([root]));
    let root_delta = state.staged_persistent_root_delta_for_test(&objects).unwrap();
    state
        .complete_commit_with_persistent_root_delta_for_test(root_delta)
        .unwrap();
    assert_eq!(
        state
            .observe_persistent_gc_commit_delta_after_commit(&mut objects, &initial_delta)
            .unwrap(),
        PersistentGcStepReport::default()
    );
    let step = |state: &mut TransactionState, objects: &mut ObjectTable| {
        state
            .persistent_gc_maintenance_step_for_test(objects, PersistentGcBudget::objects(1))
            .unwrap()
    };
    assert_eq!(
        step(&mut state, &mut objects),
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 1,
        }
    );
    assert_eq!(
        state
            .observe_persistent_gc_commit_delta_after_commit(
                &mut objects,
                &PersistentGcCommitDelta::default(),
            )
            .unwrap(),
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 0,
        }
    );

    state.begin().unwrap();
    state.acquire_object_write(&mut objects, owner).unwrap();
    state
        .stage_struct_field(&mut objects, owner, 0, ObjectValue::Ref(Some(child)))
        .unwrap();
    let mut publications = Vec::new();
    state
        .commit_object_payloads_into(&mut objects, &mut publications)
        .unwrap();
    let edge_delta = state
        .persistent_gc_commit_delta(&objects, &publications)
        .unwrap();
    assert_eq!(
        edge_delta.edges,
        BTreeSet::from([PersistentObjectEdge {
            from: owner,
            to: child,
        }])
    );

    state.complete_commit().unwrap();
    // The edge commit invalidates the mark; the restart it leaves starts
    // again from the roots at the next step.
    assert_eq!(
        state
            .observe_persistent_gc_commit_delta_after_commit(&mut objects, &edge_delta)
            .unwrap(),
        PersistentGcStepReport::default()
    );
    assert_eq!(
        state
            .persistent_gc_state
            .as_ref()
            .and_then(PersistentGcState::pending_restart),
        Some(true)
    );
    assert_eq!(
        step(&mut state, &mut objects),
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 1,
        }
    );
}

#[test]
fn persistent_gc_after_commit_observer_rejects_active_transaction_use() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x580, vec![ObjectValue::I32(8)])
        .unwrap();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(580));
    state.stage_global(0, GlobalSnapshot::GcRef(0x580)).unwrap();
    let delta = state.persistent_gc_commit_delta(&objects, &[]).unwrap();

    let err = state
        .observe_persistent_gc_commit_delta_after_commit(&mut objects, &delta)
        .unwrap_err();

    assert_eq!(delta.new_roots, object_set([root]));
    assert!(
        err.to_string()
            .contains("persistent object marker cannot run while a transaction is active"),
        "{err:?}"
    );
}

#[test]
fn persistent_gc_best_effort_observer_does_not_report_post_commit_failure() {
    let mut objects = ObjectTable::default();
    let child = objects
        .allocate_persistent_struct_for_gc_ref(0x581, vec![ObjectValue::I32(8)])
        .unwrap();
    let _root = objects
        .allocate_persistent_struct_for_gc_ref(0x582, vec![ObjectValue::Ref(Some(child))])
        .unwrap();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(581));
    state.stage_global(0, GlobalSnapshot::GcRef(0x582)).unwrap();
    let delta = state.persistent_gc_commit_delta(&objects, &[]).unwrap();
    let root_delta = state.staged_persistent_root_delta_for_test(&objects).unwrap();
    state
        .complete_commit_with_persistent_root_delta_for_test(root_delta)
        .unwrap();

    assert_eq!(
        state
            .observe_persistent_gc_commit_delta_after_commit(&mut objects, &delta)
            .unwrap(),
        PersistentGcStepReport::default()
    );
    assert_eq!(
        state
            .persistent_gc_maintenance_step_for_test(&mut objects, PersistentGcBudget::objects(1))
            .unwrap(),
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 1,
        }
    );

    objects.free(child).unwrap();
    let report = state.observe_persistent_gc_commit_delta_after_commit_best_effort(
        &mut objects,
        &PersistentGcCommitDelta::default(),
    );
    assert_eq!(report, PersistentGcStepReport::default());
    assert!(state.persistent_gc_state.is_none());
}

#[test]
fn persistent_gc_commit_delta_invalidates_cached_reachability_on_root_removal() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x583, vec![ObjectValue::Ref(None)])
        .unwrap();
    let child = objects
        .allocate_persistent_struct_for_gc_ref(0x584, vec![ObjectValue::I32(8)])
        .unwrap();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let step = |state: &mut TransactionState, objects: &mut ObjectTable| {
        state
            .persistent_gc_maintenance_step_for_test(objects, PersistentGcBudget::objects(1))
            .unwrap()
    };
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(583));
    state.stage_global(0, GlobalSnapshot::GcRef(0x583)).unwrap();
    let initial_delta = state.persistent_gc_commit_delta(&objects, &[]).unwrap();
    let root_delta = state.staged_persistent_root_delta_for_test(&objects).unwrap();
    state
        .complete_commit_with_persistent_root_delta_for_test(root_delta)
        .unwrap();
    assert_eq!(
        state
            .observe_persistent_gc_commit_delta_after_commit(&mut objects, &initial_delta)
            .unwrap(),
        PersistentGcStepReport::default()
    );
    assert_eq!(
        step(&mut state, &mut objects),
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 0,
        }
    );
    assert_eq!(
        state
            .persistent_gc_state
            .as_ref()
            .map(|mark| mark.pending_restart()),
        Some(None),
        "the root is marked"
    );

    state.begin().unwrap();
    state.stage_global(0, GlobalSnapshot::I32(0)).unwrap();
    let removal_delta = state.persistent_gc_commit_delta(&objects, &[]).unwrap();
    assert!(removal_delta.invalidates_reachable_cache);
    assert!(removal_delta.new_roots.is_empty());
    let root_delta = state.staged_persistent_root_delta_for_test(&objects).unwrap();
    state
        .complete_commit_with_persistent_root_delta_for_test(root_delta)
        .unwrap();
    assert_eq!(
        state
            .observe_persistent_gc_commit_delta_after_commit(&mut objects, &removal_delta)
            .unwrap(),
        PersistentGcStepReport::default()
    );

    state.begin().unwrap();
    state.acquire_object_write(&mut objects, root).unwrap();
    state
        .stage_struct_field(&mut objects, root, 0, ObjectValue::Ref(Some(child)))
        .unwrap();
    let mut publications = Vec::new();
    state
        .commit_object_payloads_into(&mut objects, &mut publications)
        .unwrap();
    let edge_delta = state
        .persistent_gc_commit_delta(&objects, &publications)
        .unwrap();
    assert!(edge_delta.invalidates_reachable_cache);
    state.complete_commit().unwrap();

    assert_eq!(
        state
            .observe_persistent_gc_commit_delta_after_commit(&mut objects, &edge_delta)
            .unwrap(),
        PersistentGcStepReport::default()
    );
    // The removed root's marked state did not survive: the restart finds no
    // root, so the edge out of the old root reaches nothing.
    assert_eq!(step(&mut state, &mut objects), PersistentGcStepReport::default());
    let report = state
        .finish_persistent_gc_cycle_and_sweep_for_test(&mut objects)
        .unwrap()
        .expect("the maintenance step started a mark");
    assert!(report.mark.reachable.is_empty());
}

#[test]
fn object_image_versions_stay_above_every_recorded_floor() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = TransactionRegionRuntime::new_for_test();
    // No storage configured: no floor applies.
    runtime.record_file_backed_tmemory_version_floor(500).unwrap();
    assert_eq!(runtime.next_object_image_version().unwrap(), 1);

    let engine = crate::Engine::default();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    store
        .transaction_create_file_backed_storage_for_test(
            dir.path().join("memory"),
            dir.path().join("log"),
            64,
        )
        .unwrap();
    assert_eq!(runtime.next_object_image_version().unwrap(), 2);
    // A recovered floor lifts the clock above it, once.
    runtime.record_file_backed_tmemory_version_floor(1000).unwrap();
    assert_eq!(runtime.shared_file_backed_tmemory_version_floor().unwrap(), 1000);
    assert_eq!(runtime.next_object_image_version().unwrap(), 1001);
    assert_eq!(runtime.next_object_image_version().unwrap(), 1002);
    // A lower floor never moves the clock back.
    runtime.record_file_backed_tmemory_version_floor(10).unwrap();
    assert_eq!(runtime.next_object_image_version().unwrap(), 1003);
    runtime.record_file_backed_tmemory_version_floor(5000).unwrap();
    assert_eq!(runtime.next_object_image_version().unwrap(), 5001);

    // Versions issued concurrently are distinct and above the floor.
    let issued = std::thread::scope(|scope| {
        let handles = (0..8)
            .map(|_| {
                let runtime = runtime.clone();
                scope.spawn(move || {
                    (0..1000)
                        .map(|_| runtime.next_object_image_version().unwrap())
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect::<BTreeSet<_>>()
    });
    assert_eq!(issued.len(), 8000);
    assert_eq!(issued.first().copied(), Some(5002));
    assert_eq!(issued.last().copied(), Some(13001));
}

#[test]
fn persistent_gc_invalidating_commits_leave_one_restart_from_the_current_roots() {
    let mut objects = ObjectTable::default();
    let first_child = objects
        .allocate_persistent_struct_for_gc_ref(0x590, vec![ObjectValue::I32(1)])
        .unwrap();
    let first = objects
        .allocate_persistent_struct_for_gc_ref(0x591, vec![ObjectValue::Ref(Some(first_child))])
        .unwrap();
    let second_child = objects
        .allocate_persistent_struct_for_gc_ref(0x592, vec![ObjectValue::I32(2)])
        .unwrap();
    let second = objects
        .allocate_persistent_struct_for_gc_ref(0x593, vec![ObjectValue::Ref(Some(second_child))])
        .unwrap();
    let garbage = objects
        .allocate_persistent_struct_for_gc_ref(0x594, vec![ObjectValue::I32(3)])
        .unwrap();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(590));
    // A commit with nothing to observe in a Store without roots leaves no
    // mark to finish, as the eager restart did.
    state.complete_commit().unwrap();
    assert_eq!(
        state
            .observe_persistent_gc_commit_delta_after_commit(
                &mut objects,
                &PersistentGcCommitDelta::default(),
            )
            .unwrap(),
        PersistentGcStepReport::default()
    );
    assert!(
        state
            .finish_persistent_gc_cycle_and_sweep_for_test(&mut objects)
            .unwrap()
            .is_none()
    );

    // Two invalidating commits, each bringing a root, fold into one restart.
    for (index, gc_ref) in [(0, 0x591), (1, 0x593)] {
        state.begin().unwrap();
        state.stage_global(index, GlobalSnapshot::GcRef(gc_ref)).unwrap();
        let delta = state.persistent_gc_commit_delta(&objects, &[]).unwrap();
        assert!(delta.invalidates_reachable_cache);
        let root_delta = state.staged_persistent_root_delta_for_test(&objects).unwrap();
        state
            .complete_commit_with_persistent_root_delta_for_test(root_delta)
            .unwrap();
        assert_eq!(
            state
                .observe_persistent_gc_commit_delta_after_commit(&mut objects, &delta)
                .unwrap(),
            PersistentGcStepReport::default()
        );
        assert_eq!(
            state
                .persistent_gc_state
                .as_ref()
                .and_then(PersistentGcState::pending_restart),
            Some(true)
        );
    }
    // A commit that changes nothing traced keeps the restart pending: it
    // does no marking work of its own.
    assert_eq!(
        state
            .observe_persistent_gc_commit_delta_after_commit(
                &mut objects,
                &PersistentGcCommitDelta::default(),
            )
            .unwrap(),
        PersistentGcStepReport::default()
    );

    let report = state
        .finish_persistent_gc_cycle_and_sweep_for_test(&mut objects)
        .unwrap()
        .expect("the pending restart is finished from the roots");
    assert_eq!(
        report.mark.reachable,
        object_set([first, first_child, second, second_child])
    );
    assert_eq!(report.sweep.removed_objects, vec![garbage]);
    assert!(state.persistent_gc_state.is_none());
}

#[test]
fn persistent_gc_pending_restart_seeds_at_the_current_shared_epoch() {
    let runtime = TransactionRegionRuntime::default();
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x598, vec![ObjectValue::I32(1)])
        .unwrap();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::default();
    state.set_shared_region_runtime(Some(runtime.clone()));
    state.install_recovered_persistent_roots([root]).unwrap();
    state
        .persistent_gc_maintenance_step_for_test(&mut objects, PersistentGcBudget::objects(1))
        .unwrap();
    let old_epoch = runtime.persistent_gc_epoch().unwrap();
    assert_eq!(
        state.persistent_gc_state.as_ref().unwrap().shared_epoch(),
        Some(old_epoch)
    );

    let invalidating = PersistentGcCommitDelta {
        invalidates_reachable_cache: true,
        ..PersistentGcCommitDelta::default()
    };
    assert_eq!(
        state
            .observe_persistent_gc_commit_delta_after_commit(&mut objects, &invalidating)
            .unwrap(),
        PersistentGcStepReport::default()
    );
    runtime
        .set_persistent_gc_policy_for_test(Arc::new(CurrentStatePersistentGc))
        .unwrap();
    let new_epoch = runtime.persistent_gc_epoch().unwrap();
    assert_eq!(new_epoch, old_epoch + 1);
    // A pending restart is not stale: it stays pending across the epoch
    // change and is seeded at the epoch current when it runs.
    assert_eq!(
        state
            .observe_persistent_gc_commit_delta_after_commit(
                &mut objects,
                &PersistentGcCommitDelta::default(),
            )
            .unwrap(),
        PersistentGcStepReport::default()
    );
    assert_eq!(
        state
            .persistent_gc_state
            .as_ref()
            .and_then(PersistentGcState::pending_restart),
        Some(false)
    );
    assert_eq!(
        state
            .persistent_gc_maintenance_step_for_test(&mut objects, PersistentGcBudget::objects(1))
            .unwrap(),
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 0,
        }
    );
    assert_eq!(
        state.persistent_gc_state.as_ref().unwrap().shared_epoch(),
        Some(new_epoch)
    );
}

#[test]
fn persistent_gc_commit_barrier_enqueues_child_when_owner_is_marked() {
    let mut objects = ObjectTable::default();
    let child = objects
        .allocate_persistent_struct_for_gc_ref(0x541, vec![ObjectValue::I32(1)])
        .unwrap();
    let owner = objects
        .allocate_persistent_struct_for_gc_ref(0x542, vec![ObjectValue::Ref(None)])
        .unwrap();

    let mut state = PersistentGcState::new(&mut objects, [owner]).unwrap();
    assert_eq!(
        state
            .mark_step(&mut objects, PersistentGcBudget::objects(1))
            .unwrap(),
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 0,
        }
    );
    assert!(state.is_complete());

    let delta = {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut tx = TransactionState::new_for_test(TransactionId::from_raw(541));
        tx.acquire_object_write(&mut objects, owner).unwrap();
        tx.stage_struct_field(&mut objects, owner, 0, ObjectValue::Ref(Some(child)))
            .unwrap();
        let mut publications = Vec::new();
        tx.commit_object_payloads_into(&mut objects, &mut publications)
            .unwrap();
        tx.persistent_gc_commit_delta(&objects, &publications)
            .unwrap()
    };

    assert_eq!(
        delta,
        PersistentGcCommitDelta {
            new_roots: BTreeSet::new(),
            edges: BTreeSet::from([PersistentObjectEdge {
                from: owner,
                to: child,
            }]),
            invalidates_reachable_cache: true,
        }
    );

    assert_eq!(
        state
            .observe_commit_delta(&mut objects, &delta, PersistentGcBudget::objects(1))
            .unwrap(),
        PersistentGcStepReport {
            scanned_objects: 1,
            enqueued_objects: 0,
        }
    );
    assert!(state.is_complete());
    assert_eq!(
        state.into_report(&objects).unwrap().reachable,
        object_set([owner, child])
    );
}

#[test]
fn persistent_gc_commit_barrier_ignores_child_when_owner_is_unmarked() {
    let mut objects = ObjectTable::default();
    let child = objects
        .allocate_persistent_struct_for_gc_ref(0x543, vec![ObjectValue::I32(2)])
        .unwrap();
    let owner = objects
        .allocate_persistent_struct_for_gc_ref(0x544, vec![ObjectValue::Ref(None)])
        .unwrap();

    let delta = {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut tx = TransactionState::new_for_test(TransactionId::from_raw(542));
        tx.acquire_object_write(&mut objects, owner).unwrap();
        tx.stage_struct_field(&mut objects, owner, 0, ObjectValue::Ref(Some(child)))
            .unwrap();
        let mut publications = Vec::new();
        tx.commit_object_payloads_into(&mut objects, &mut publications)
            .unwrap();
        tx.persistent_gc_commit_delta(&objects, &publications)
            .unwrap()
    };

    let mut state = PersistentGcState::new(&mut objects, []).unwrap();
    assert_eq!(
        state
            .observe_commit_delta(&mut objects, &delta, PersistentGcBudget::objects(1))
            .unwrap(),
        PersistentGcStepReport {
            scanned_objects: 0,
            enqueued_objects: 0,
        }
    );
    assert!(state.is_complete());

    let report = state.into_report(&objects).unwrap();
    assert!(report.reachable.is_empty());
    assert_eq!(report.unreachable_persistent, object_set([owner, child]));
}

#[test]
fn persistent_gc_volatile_sweep_reports_unreachable_objects() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x550, vec![ObjectValue::Ref(None)])
        .unwrap();
    let garbage = objects
        .allocate_persistent_struct_for_gc_ref(0x551, vec![ObjectValue::I32(9)])
        .unwrap();
    let child = objects
        .allocate_persistent_struct_for_gc_ref(0x552, vec![ObjectValue::I32(3)])
        .unwrap();
    objects
        .update_payload(
            root,
            ObjectPayload::Struct(vec![ObjectValue::Ref(Some(child))]),
        )
        .unwrap();

    let mark = PersistentObjectMarker::mark(&mut objects, [root]).unwrap();
    let report = objects
        .apply_volatile_persistent_sweep_uncoordinated(&mark)
        .unwrap();

    assert_eq!(report.retained_objects, vec![root, child]);
    assert_eq!(report.removed_objects, vec![garbage]);
}

#[test]
fn persistent_gc_volatile_sweep_removes_unreachable_slots_when_requested() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x553, vec![ObjectValue::I32(1)])
        .unwrap();
    let garbage = objects
        .allocate_persistent_struct_for_gc_ref(0x554, vec![ObjectValue::I32(2)])
        .unwrap();

    let mark = PersistentObjectMarker::mark(&mut objects, [root]).unwrap();
    let report = objects
        .apply_volatile_persistent_sweep_uncoordinated(&mark)
        .unwrap();

    assert_eq!(report.retained_objects, vec![root]);
    assert_eq!(report.removed_objects, vec![garbage]);
    assert!(objects.live_slot(garbage).is_err());
    assert_eq!(
        objects.known_object_id_for_live_gc_ref_bridge(0x553),
        Some(root)
    );
    assert_eq!(objects.known_object_id_for_live_gc_ref_bridge(0x554), None);
}

#[test]
fn persistent_gc_volatile_sweep_does_not_persist_dead_state() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x555, vec![ObjectValue::I32(5)])
        .unwrap();
    let garbage = objects
        .allocate_persistent_struct_for_gc_ref(0x556, vec![ObjectValue::I32(6)])
        .unwrap();
    let garbage_handle = objects.current_record_handle_for_test(garbage).unwrap();
    let garbage_bytes = objects.heap.record_bytes_for_test(garbage_handle).unwrap();

    let mark = PersistentObjectMarker::mark(&mut objects, [root]).unwrap();
    objects
        .apply_volatile_persistent_sweep_uncoordinated(&mark)
        .unwrap();

    assert!(objects.live_slot(garbage).is_err());
    assert_eq!(
        objects.heap.record_bytes_for_test(garbage_handle).unwrap(),
        garbage_bytes
    );

    objects.rebuild_volatile_index_from_heap().unwrap();

    assert_eq!(
        objects.current_record_handle_for_test(garbage).unwrap(),
        garbage_handle
    );
    assert_eq!(
        objects.payload(garbage).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(6)])
    );
}

#[test]
fn persistent_gc_volatile_sweep_rejects_invalid_mark_graph_directly() {
    let mut objects = ObjectTable::default();
    let live = objects
        .allocate_persistent_struct_for_gc_ref(0x557, vec![ObjectValue::I32(7)])
        .unwrap();
    let mark = PersistentObjectMarkReport {
        invalid_roots: vec![PersistentRootError {
            root: ObjectId {
                object_index: 77_777,
            },
            kind: PersistentRootErrorKind::Missing,
        }],
        ..Default::default()
    };

    let err = objects
        .apply_volatile_persistent_sweep_uncoordinated(&mark)
        .unwrap_err();

    assert!(
        err.to_string()
            .contains("persistent object sweep requires a valid mark graph"),
        "{err:?}"
    );
    assert!(objects.live_slot(live).is_ok());
}

#[test]
fn persistent_mark_sweep_rejects_invalid_root_before_sweep() {
    let mut objects = ObjectTable::default();
    let live = objects
        .allocate_persistent_struct_for_gc_ref(0x650, vec![ObjectValue::I32(1)])
        .unwrap();
    let missing = ObjectId {
        object_index: 99_999,
    };

    let err = objects
        .persistent_mark_sweep_from_roots_uncoordinated_for_test([missing])
        .unwrap_err();

    assert!(
        err.to_string()
            .contains("persistent object sweep requires a valid mark graph"),
        "{err:?}"
    );
    assert!(objects.live_slot(live).is_ok());
}

#[test]
fn persistent_mark_sweep_rejects_dangling_ref_before_sweep() {
    let mut objects = ObjectTable::default();
    let missing = ObjectId {
        object_index: 88_888,
    };
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x651, vec![ObjectValue::Ref(Some(missing))])
        .unwrap();
    let garbage = objects
        .allocate_persistent_struct_for_gc_ref(0x652, vec![ObjectValue::I32(2)])
        .unwrap();

    let err = objects
        .persistent_mark_sweep_from_roots_uncoordinated_for_test([root])
        .unwrap_err();

    assert!(
        err.to_string()
            .contains("persistent object sweep requires a valid mark graph"),
        "{err:?}"
    );
    assert!(objects.live_slot(root).is_ok());
    assert!(objects.live_slot(garbage).is_ok());
}

#[test]
fn persistent_object_marker_budgeted_state_rejects_zero_budget_with_pending_work() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x509, vec![ObjectValue::I32(9)])
        .unwrap();

    let mut state = PersistentGcState::new(&mut objects, [root]).unwrap();

    let err = state
        .mark_step(&mut objects, PersistentGcBudget::objects(0))
        .unwrap_err();

    assert!(
        err.to_string()
            .contains("persistent object marker budget must scan at least one object"),
        "{err:?}"
    );
}

#[test]
fn persistent_object_marker_budgeted_state_rejects_incomplete_report() {
    let mut objects = ObjectTable::default();
    let leaf = objects
        .allocate_persistent_struct_for_gc_ref(0x50a, vec![ObjectValue::I32(10)])
        .unwrap();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x50b, vec![ObjectValue::Ref(Some(leaf))])
        .unwrap();

    let state = PersistentGcState::new(&mut objects, [root]).unwrap();

    let err = state.into_report(&objects).unwrap_err();

    assert!(
        err.to_string()
            .contains("persistent object marker cannot report with pending work"),
        "{err:?}"
    );
}

#[test]
fn persistent_object_marker_budgeted_state_rejects_active_transaction_use() {
    let mut objects = ObjectTable::default();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x50c, vec![ObjectValue::I32(12)])
        .unwrap();
    let mut state = PersistentGcState::new(&mut objects, [root]).unwrap();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let _state = TransactionState::new_for_test(TransactionId::from_raw(532));

    let err = state
        .mark_step(&mut objects, PersistentGcBudget::objects(1))
        .unwrap_err();

    assert!(
        err.to_string()
            .contains("persistent object marker cannot run while a transaction is active"),
        "{err:?}"
    );
}

#[test]
fn persistent_object_marker_preserves_lifo_dangling_ref_order() {
    let mut objects = ObjectTable::default();
    let left_missing = ObjectId { object_index: 201 };
    let right_missing = ObjectId { object_index: 202 };
    let left = objects
        .allocate_persistent_struct_for_gc_ref(0x50d, vec![ObjectValue::Ref(Some(left_missing))])
        .unwrap();
    let right = objects
        .allocate_persistent_struct_for_gc_ref(0x50e, vec![ObjectValue::Ref(Some(right_missing))])
        .unwrap();
    let root = objects
        .allocate_persistent_struct_for_gc_ref(
            0x50f,
            vec![ObjectValue::Ref(Some(left)), ObjectValue::Ref(Some(right))],
        )
        .unwrap();

    let report = PersistentObjectMarker::mark(&mut objects, [root]).unwrap();

    assert_eq!(
        report.dangling_refs,
        vec![
            DanglingObjectRef {
                from: right,
                to: right_missing,
                kind: DanglingObjectRefKind::Missing,
            },
            DanglingObjectRef {
                from: left,
                to: left_missing,
                kind: DanglingObjectRefKind::Missing,
            },
        ]
    );
}

#[test]
fn persistent_object_marker_handles_cycles_and_shared_children() {
    let mut objects = ObjectTable::default();
    let shared = objects
        .allocate_persistent_struct_for_gc_ref(0x511, vec![ObjectValue::I32(7)])
        .unwrap();
    let left = objects
        .allocate_persistent_struct_for_gc_ref(
            0x512,
            vec![ObjectValue::Ref(Some(shared)), ObjectValue::Ref(None)],
        )
        .unwrap();
    let right = objects
        .allocate_persistent_struct_for_gc_ref(
            0x513,
            vec![ObjectValue::Ref(Some(shared)), ObjectValue::Ref(Some(left))],
        )
        .unwrap();
    objects
        .update_payload(
            left,
            ObjectPayload::Struct(vec![
                ObjectValue::Ref(Some(shared)),
                ObjectValue::Ref(Some(right)),
            ]),
        )
        .unwrap();

    let report = PersistentObjectMarker::mark(&mut objects, [left]).unwrap();

    assert_eq!(report.reachable, object_set([left, right, shared]));
    assert!(report.unreachable_persistent.is_empty());
    assert!(report.invalid_roots.is_empty());
    assert!(report.dangling_refs.is_empty());
}

#[test]
fn persistent_object_marker_reports_invalid_roots() {
    let mut objects = ObjectTable::default();
    let volatile = objects.allocate_struct(vec![ObjectValue::I32(1)]).unwrap();
    let missing = ObjectId { object_index: 999 };

    let report = PersistentObjectMarker::mark(&mut objects, [volatile, missing]).unwrap();

    assert!(report.reachable.is_empty());
    assert!(report.unreachable_persistent.is_empty());
    assert_eq!(
        report.invalid_roots,
        vec![
            PersistentRootError {
                root: volatile,
                kind: PersistentRootErrorKind::NotPersistent,
            },
            PersistentRootError {
                root: missing,
                kind: PersistentRootErrorKind::Missing,
            },
        ]
    );
    assert!(report.dangling_refs.is_empty());
}

#[test]
fn persistent_object_marker_reports_dangling_child_refs() {
    let mut objects = ObjectTable::default();
    let missing = ObjectId { object_index: 99 };
    let root = objects
        .allocate_persistent_struct_for_gc_ref(0x521, vec![ObjectValue::Ref(Some(missing))])
        .unwrap();

    let report = PersistentObjectMarker::mark(&mut objects, [root]).unwrap();

    assert_eq!(report.reachable, object_set([root]));
    assert!(report.unreachable_persistent.is_empty());
    assert_eq!(
        report.dangling_refs,
        vec![DanglingObjectRef {
            from: root,
            to: missing,
            kind: DanglingObjectRefKind::Missing,
        }]
    );
    assert!(report.invalid_roots.is_empty());
}

#[test]
fn persistent_object_marker_rejects_layout_tracing_errors() {
    let mut recovered_type_layouts = TypeLayoutRegistry::default();
    recovered_type_layouts
        .insert(type_layout::PersistentTypeLayout::Struct {
            id: type_layout::TypeLayoutId::new(307).unwrap(),
            fingerprint: 0x5354_5255_4354_0307,
            body_size: 40,
            fields: vec![type_layout::StructTraceField {
                field_index: 0,
                field_offset: 20,
                value_size: 20,
                kind: type_layout::TraceSlotKind::ObjectRef,
            }],
        })
        .unwrap();
    let mut rebuilt = ObjectTable::default();
    let (winners, recovered_source) = synthetic_recovered_winners_for_test(|source| {
        vec![recovered_object_winner_for_test(
            source,
            41,
            3,
            ObjectKind::Struct as u16,
            307,
            encode_object_record_for_test(
                41,
                3,
                307,
                &ObjectPayload::Struct(vec![ObjectValue::I32(1)]),
            )
            .unwrap(),
        )]
    });
    rebuilt
        .rebuild_from_recovery_with_source_for_test(
            &recovered_type_layouts,
            &winners,
            recovered_source.clone(),
        )
        .unwrap();

    let err =
        PersistentObjectMarker::mark(&mut rebuilt, [ObjectId { object_index: 41 }]).unwrap_err();

    let error = format!("{err:?}");
    assert!(
        error.contains("persistent struct trace field range exceeds payload length"),
        "{error}"
    );
}

#[test]
fn persistent_object_marker_rejects_active_transaction() {
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x531, vec![ObjectValue::I32(1)])
        .unwrap();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let _state = TransactionState::new_for_test(TransactionId::from_raw(531));

    let err = PersistentObjectMarker::mark(&mut objects, [object]).unwrap_err();

    assert!(
        err.to_string()
            .contains("persistent object marker cannot run while a transaction is active"),
        "{err:?}"
    );
}

#[test]
fn persistent_object_marker_marks_recovered_root_ids() {
    let region = sample_region_with_two_object_winners_and_global_root();
    let recovered = crate::runtime::vm::recover_region_for_test(&region).unwrap();
    // Explicit publication inventory for this isolated parser/ObjectTable/marker fixture.
    let (winners, recovered_source) =
        copy_recovered_winners_from_view_into_synthetic_source_for_test(
            &region.view(),
            &recovered
                .materialize_objects_for_diagnostics(&region.view())
                .unwrap(),
        );
    let mut rebuilt = ObjectTable::default();
    rebuilt
        .rebuild_from_recovery_with_source_for_test(
            &recovered.type_layouts,
            &winners,
            recovered_source.clone(),
        )
        .unwrap();
    let roots = recovered
        .root_object_ids
        .iter()
        .map(|&object_index| ObjectId { object_index });

    let report = PersistentObjectMarker::mark(&mut rebuilt, roots).unwrap();

    assert_eq!(
        report.reachable,
        object_set([ObjectId { object_index: 42 }, ObjectId { object_index: 41 }])
    );
    assert!(report.unreachable_persistent.is_empty());
    assert!(report.invalid_roots.is_empty());
    assert!(report.dangling_refs.is_empty());
}

mod persistent_gc_recovery_locations {
    use super::*;

    #[test]
    fn persistent_gc_recovery_winner_records_data_location() {
        let region = sample_region_with_two_object_winners();
        let recovered = crate::runtime::vm::recover_region_for_test(&region).unwrap();
        // Explicit publication inventory for this isolated parser/ObjectTable/marker fixture.
        let winners = recovered
            .materialize_objects_for_diagnostics(&region.view())
            .unwrap();
        let winner = winners
            .into_iter()
            .find(|winner| winner.object_id == 41)
            .unwrap();

        assert!(winner.data_block > 0);
        assert!(winner.record_len > 0);
    }

    #[test]
    fn persistent_gc_recovery_filter_reports_reachable_record_locations() {
        let mut recovered_type_layouts = TypeLayoutRegistry::default();
        recovered_type_layouts
            .insert(recovery_test_struct_layout(7))
            .unwrap();
        let (fixture_source, recovered_source) = synthetic_recovered_mapped_source_for_test();

        let winner41 = recovered_object_winner_with_location_for_test(
            &fixture_source,
            41,
            3,
            ObjectKind::Struct as u16,
            7,
            11,
            101,
            encode_object_record_for_test(
                41,
                3,
                7,
                &ObjectPayload::Struct(vec![
                    ObjectValue::I32(1),
                    ObjectValue::Ref(Some(ObjectId { object_index: 42 })),
                ]),
            )
            .unwrap(),
        );
        let winner42 = recovered_object_winner_with_location_for_test(
            &fixture_source,
            42,
            4,
            ObjectKind::Struct as u16,
            7,
            12,
            202,
            encode_object_record_for_test(
                42,
                4,
                7,
                &ObjectPayload::Struct(vec![ObjectValue::I32(2), ObjectValue::Ref(None)]),
            )
            .unwrap(),
        );
        let winner43 = recovered_object_winner_with_location_for_test(
            &fixture_source,
            43,
            5,
            ObjectKind::Struct as u16,
            7,
            13,
            303,
            encode_object_record_for_test(
                43,
                5,
                7,
                &ObjectPayload::Struct(vec![ObjectValue::I32(3), ObjectValue::Ref(None)]),
            )
            .unwrap(),
        );

        let report = ObjectTable::persistent_recovery_gc_report_mapped(
            &recovered_type_layouts,
            &[winner41.clone(), winner42.clone(), winner43],
            &[41],
            recovered_source.clone(),
        )
        .unwrap();

        assert_eq!(
            report.reachable_record_locations,
            vec![
                recovered_record_location_for_test(&winner41),
                recovered_record_location_for_test(&winner42),
            ]
        );
    }

    #[test]
    fn persistent_gc_recovery_filter_reports_unreachable_record_locations() {
        let mut recovered_type_layouts = TypeLayoutRegistry::default();
        recovered_type_layouts
            .insert(recovery_test_struct_layout(7))
            .unwrap();
        let (fixture_source, recovered_source) = synthetic_recovered_mapped_source_for_test();

        let winner41 = recovered_object_winner_with_location_for_test(
            &fixture_source,
            41,
            3,
            ObjectKind::Struct as u16,
            7,
            11,
            101,
            encode_object_record_for_test(
                41,
                3,
                7,
                &ObjectPayload::Struct(vec![
                    ObjectValue::I32(1),
                    ObjectValue::Ref(Some(ObjectId { object_index: 42 })),
                ]),
            )
            .unwrap(),
        );
        let winner42 = recovered_object_winner_with_location_for_test(
            &fixture_source,
            42,
            4,
            ObjectKind::Struct as u16,
            7,
            12,
            202,
            encode_object_record_for_test(
                42,
                4,
                7,
                &ObjectPayload::Struct(vec![ObjectValue::I32(2), ObjectValue::Ref(None)]),
            )
            .unwrap(),
        );
        let winner43 = recovered_object_winner_with_location_for_test(
            &fixture_source,
            43,
            5,
            ObjectKind::Struct as u16,
            7,
            13,
            303,
            encode_object_record_for_test(
                43,
                5,
                7,
                &ObjectPayload::Struct(vec![ObjectValue::I32(3), ObjectValue::Ref(None)]),
            )
            .unwrap(),
        );

        let report = ObjectTable::persistent_recovery_gc_report_mapped(
            &recovered_type_layouts,
            &[winner41, winner42, winner43.clone()],
            &[41],
            recovered_source.clone(),
        )
        .unwrap();

        assert_eq!(
            report.unreachable_record_locations,
            vec![recovered_record_location_for_test(&winner43)]
        );
    }
}

#[test]
fn pre_gc_object_recovery_closure_handles_cycles_nested_reachability_and_unreachable_winners() {
    let mut recovered_type_layouts = TypeLayoutRegistry::default();
    recovered_type_layouts
        .insert(recovery_test_struct_layout(7))
        .unwrap();

    let (winners, recovered_source) = synthetic_recovered_winners_for_test(|source| {
        vec![
            recovered_object_winner_for_test(
                source,
                41,
                3,
                ObjectKind::Struct as u16,
                7,
                encode_object_record_for_test(
                    41,
                    3,
                    7,
                    &ObjectPayload::Struct(vec![
                        ObjectValue::I32(1),
                        ObjectValue::Ref(Some(ObjectId { object_index: 42 })),
                    ]),
                )
                .unwrap(),
            ),
            recovered_object_winner_for_test(
                source,
                42,
                4,
                ObjectKind::Struct as u16,
                7,
                encode_object_record_for_test(
                    42,
                    4,
                    7,
                    &ObjectPayload::Struct(vec![
                        ObjectValue::I32(2),
                        ObjectValue::Ref(Some(ObjectId { object_index: 43 })),
                    ]),
                )
                .unwrap(),
            ),
            recovered_object_winner_for_test(
                source,
                43,
                5,
                ObjectKind::Struct as u16,
                7,
                encode_object_record_for_test(
                    43,
                    5,
                    7,
                    &ObjectPayload::Struct(vec![
                        ObjectValue::I32(3),
                        ObjectValue::Ref(Some(ObjectId { object_index: 41 })),
                    ]),
                )
                .unwrap(),
            ),
            recovered_object_winner_for_test(
                source,
                44,
                6,
                ObjectKind::Struct as u16,
                7,
                encode_object_record_for_test(
                    44,
                    6,
                    7,
                    &ObjectPayload::Struct(vec![ObjectValue::I32(4), ObjectValue::Ref(None)]),
                )
                .unwrap(),
            ),
        ]
    });

    let mut rebuilt = ObjectTable::default();
    let report = rebuilt
        .rebuild_reachable_from_recovery_with_source_for_test(
            &recovered_type_layouts,
            &winners,
            &[41],
            recovered_source.clone(),
        )
        .unwrap();

    assert_eq!(
        report.mark.reachable,
        object_set([
            ObjectId { object_index: 41 },
            ObjectId { object_index: 42 },
            ObjectId { object_index: 43 },
        ])
    );
    assert_eq!(
        report.mark.unreachable_persistent,
        object_set([ObjectId { object_index: 44 }])
    );
    assert_eq!(report.installed_winners, vec![41, 42, 43]);
    assert_eq!(report.skipped_unreachable_winners, vec![44]);
    assert_eq!(
        rebuilt
            .trace_object_ids(ObjectId { object_index: 43 })
            .unwrap(),
        vec![ObjectId { object_index: 41 }]
    );
    assert!(rebuilt.payload(ObjectId { object_index: 44 }).is_err());
    assert!(rebuilt.payload(ObjectId { object_index: 45 }).is_err());
    assert_eq!(rebuilt.live_count(), 3);
}

#[test]
fn persistent_gc_recovery_filter_installs_only_reachable_winners() {
    let mut recovered_type_layouts = TypeLayoutRegistry::default();
    recovered_type_layouts
        .insert(recovery_test_struct_layout(7))
        .unwrap();

    let (winners, recovered_source) = synthetic_recovered_winners_for_test(|source| {
        vec![
            recovered_object_winner_for_test(
                source,
                41,
                3,
                ObjectKind::Struct as u16,
                7,
                encode_object_record_for_test(
                    41,
                    3,
                    7,
                    &ObjectPayload::Struct(vec![
                        ObjectValue::I32(1),
                        ObjectValue::Ref(Some(ObjectId { object_index: 42 })),
                    ]),
                )
                .unwrap(),
            ),
            recovered_object_winner_for_test(
                source,
                42,
                4,
                ObjectKind::Struct as u16,
                7,
                encode_object_record_for_test(
                    42,
                    4,
                    7,
                    &ObjectPayload::Struct(vec![ObjectValue::I32(2), ObjectValue::Ref(None)]),
                )
                .unwrap(),
            ),
            recovered_object_winner_for_test(
                source,
                43,
                5,
                ObjectKind::Struct as u16,
                7,
                encode_object_record_for_test(
                    43,
                    5,
                    7,
                    &ObjectPayload::Struct(vec![ObjectValue::I32(3), ObjectValue::Ref(None)]),
                )
                .unwrap(),
            ),
        ]
    });

    let mut rebuilt = ObjectTable::default();
    let report = rebuilt
        .rebuild_reachable_from_recovery_with_source_for_test(
            &recovered_type_layouts,
            &winners,
            &[41],
            recovered_source.clone(),
        )
        .unwrap();

    assert_eq!(report.installed_winners, vec![41, 42]);
    assert_eq!(
        rebuilt.payload(ObjectId { object_index: 41 }).unwrap(),
        ObjectPayload::Struct(vec![
            ObjectValue::I32(1),
            ObjectValue::Ref(Some(ObjectId { object_index: 42 })),
        ])
    );
    assert_eq!(
        rebuilt.payload(ObjectId { object_index: 42 }).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(2), ObjectValue::Ref(None)])
    );
    assert!(rebuilt.payload(ObjectId { object_index: 43 }).is_err());
}

#[test]
fn persistent_gc_recovery_filter_keeps_reachable_child_not_explicit_root() {
    let mut recovered_type_layouts = TypeLayoutRegistry::default();
    recovered_type_layouts
        .insert(recovery_test_struct_layout(7))
        .unwrap();

    let (winners, recovered_source) = synthetic_recovered_winners_for_test(|source| {
        vec![
            recovered_object_winner_for_test(
                source,
                41,
                3,
                ObjectKind::Struct as u16,
                7,
                encode_object_record_for_test(
                    41,
                    3,
                    7,
                    &ObjectPayload::Struct(vec![
                        ObjectValue::I32(1),
                        ObjectValue::Ref(Some(ObjectId { object_index: 42 })),
                    ]),
                )
                .unwrap(),
            ),
            recovered_object_winner_for_test(
                source,
                42,
                4,
                ObjectKind::Struct as u16,
                7,
                encode_object_record_for_test(
                    42,
                    4,
                    7,
                    &ObjectPayload::Struct(vec![ObjectValue::I32(2), ObjectValue::Ref(None)]),
                )
                .unwrap(),
            ),
        ]
    });

    let mut rebuilt = ObjectTable::default();
    let report = rebuilt
        .rebuild_reachable_from_recovery_with_source_for_test(
            &recovered_type_layouts,
            &winners,
            &[41],
            recovered_source.clone(),
        )
        .unwrap();

    assert_eq!(
        report.mark.reachable,
        object_set([ObjectId { object_index: 41 }, ObjectId { object_index: 42 }])
    );
    assert!(report.mark.invalid_roots.is_empty());
    assert!(report.mark.dangling_refs.is_empty());
    assert_eq!(
        rebuilt
            .trace_object_ids(ObjectId { object_index: 41 })
            .unwrap(),
        vec![ObjectId { object_index: 42 }]
    );
}

#[test]
fn persistent_gc_recovery_filter_reports_unreachable_winners() {
    let mut recovered_type_layouts = TypeLayoutRegistry::default();
    recovered_type_layouts
        .insert(recovery_test_struct_layout(7))
        .unwrap();

    let (winners, recovered_source) = synthetic_recovered_winners_for_test(|source| {
        vec![
            recovered_object_winner_for_test(
                source,
                41,
                3,
                ObjectKind::Struct as u16,
                7,
                encode_object_record_for_test(
                    41,
                    3,
                    7,
                    &ObjectPayload::Struct(vec![
                        ObjectValue::I32(1),
                        ObjectValue::Ref(Some(ObjectId { object_index: 42 })),
                    ]),
                )
                .unwrap(),
            ),
            recovered_object_winner_for_test(
                source,
                42,
                4,
                ObjectKind::Struct as u16,
                7,
                encode_object_record_for_test(
                    42,
                    4,
                    7,
                    &ObjectPayload::Struct(vec![ObjectValue::I32(2), ObjectValue::Ref(None)]),
                )
                .unwrap(),
            ),
            recovered_object_winner_for_test(
                source,
                43,
                5,
                ObjectKind::Struct as u16,
                7,
                encode_object_record_for_test(
                    43,
                    5,
                    7,
                    &ObjectPayload::Struct(vec![ObjectValue::I32(3), ObjectValue::Ref(None)]),
                )
                .unwrap(),
            ),
        ]
    });

    let mut rebuilt = ObjectTable::default();
    let report = rebuilt
        .rebuild_reachable_from_recovery_with_source_for_test(
            &recovered_type_layouts,
            &winners,
            &[41],
            recovered_source.clone(),
        )
        .unwrap();

    assert_eq!(
        report.mark.reachable,
        object_set([ObjectId { object_index: 41 }, ObjectId { object_index: 42 }])
    );
    assert_eq!(
        report.mark.unreachable_persistent,
        object_set([ObjectId { object_index: 43 }])
    );
    assert_eq!(report.installed_winners, vec![41, 42]);
    assert_eq!(report.skipped_unreachable_winners, vec![43]);
}

#[test]
fn persistent_gc_recovery_filter_rejects_missing_type_layout() {
    let (winners, recovered_source) = synthetic_recovered_winners_for_test(|source| {
        vec![recovered_object_winner_for_test(
            source,
            41,
            3,
            ObjectKind::Struct as u16,
            999,
            encode_object_record_for_test(
                41,
                3,
                999,
                &ObjectPayload::Struct(vec![ObjectValue::I32(1), ObjectValue::Ref(None)]),
            )
            .unwrap(),
        )]
    });
    let mut rebuilt = ObjectTable::default();

    let err = rebuilt
        .rebuild_reachable_from_recovery_with_source_for_test(
            &TypeLayoutRegistry::default(),
            &winners,
            &[41],
            recovered_source.clone(),
        )
        .unwrap_err();

    assert!(
        err.to_string()
            .contains("unknown persistent type layout id: 999"),
        "{err:?}"
    );
}

#[test]
fn persistent_gc_recovery_filter_skips_unreachable_winner_with_missing_type_layout() {
    let mut recovered_type_layouts = TypeLayoutRegistry::default();
    recovered_type_layouts
        .insert(recovery_test_struct_layout(7))
        .unwrap();

    let (winners, recovered_source) = synthetic_recovered_winners_for_test(|source| {
        vec![
            recovered_object_winner_for_test(
                source,
                41,
                3,
                ObjectKind::Struct as u16,
                7,
                encode_object_record_for_test(
                    41,
                    3,
                    7,
                    &ObjectPayload::Struct(vec![ObjectValue::I32(1), ObjectValue::Ref(None)]),
                )
                .unwrap(),
            ),
            recovered_object_winner_for_test(
                source,
                43,
                5,
                ObjectKind::Struct as u16,
                999,
                encode_object_record_for_test(
                    43,
                    5,
                    999,
                    &ObjectPayload::Struct(vec![ObjectValue::I32(3), ObjectValue::Ref(None)]),
                )
                .unwrap(),
            ),
        ]
    });

    let mut rebuilt = ObjectTable::default();
    let report = rebuilt
        .rebuild_reachable_from_recovery_with_source_for_test(
            &recovered_type_layouts,
            &winners,
            &[41],
            recovered_source.clone(),
        )
        .unwrap();

    assert_eq!(report.installed_winners, vec![41]);
    assert_eq!(report.skipped_unreachable_winners, vec![43]);
    assert_eq!(
        report.mark.reachable,
        object_set([ObjectId { object_index: 41 }])
    );
    assert_eq!(
        report.mark.unreachable_persistent,
        object_set([ObjectId { object_index: 43 }])
    );
    assert_eq!(rebuilt.live_count(), 1);
    assert_eq!(
        rebuilt.payload(ObjectId { object_index: 41 }).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(1), ObjectValue::Ref(None)])
    );
    assert!(rebuilt.payload(ObjectId { object_index: 43 }).is_err());
}

#[test]
fn persistent_gc_recovery_filter_preserves_destination_table_on_error() {
    let mut objects = ObjectTable::default();
    let sentinel = objects
        .allocate_persistent_struct_for_gc_ref(0x601, vec![ObjectValue::I32(9)])
        .unwrap();
    let sentinel_payload = objects.payload(sentinel).unwrap();
    let sentinel_handle = objects.current_record_handle_for_test(sentinel).unwrap();
    let sentinel_live_count = objects.live_count();

    let (winners, recovered_source) = synthetic_recovered_winners_for_test(|source| {
        vec![recovered_object_winner_for_test(
            source,
            41,
            3,
            ObjectKind::Struct as u16,
            999,
            encode_object_record_for_test(
                41,
                3,
                999,
                &ObjectPayload::Struct(vec![ObjectValue::I32(1), ObjectValue::Ref(None)]),
            )
            .unwrap(),
        )]
    });

    let err = objects
        .rebuild_reachable_from_recovery_with_source_for_test(
            &TypeLayoutRegistry::default(),
            &winners,
            &[41],
            recovered_source.clone(),
        )
        .unwrap_err();

    assert!(
        err.to_string()
            .contains("unknown persistent type layout id: 999"),
        "{err:?}"
    );
    assert_eq!(objects.live_count(), sentinel_live_count);
    assert_eq!(objects.payload(sentinel).unwrap(), sentinel_payload);
    assert_eq!(
        objects.current_record_handle_for_test(sentinel).unwrap(),
        sentinel_handle
    );
}

fn sample_region_with_two_object_winners_and_global_root()
-> crate::runtime::vm::block_region::VMemoryBlockRegion {
    let mut region =
        crate::runtime::vm::block_region::VMemoryBlockRegion::new_for_test(32).unwrap();
    let stream1 = region.alloc_stream(1).unwrap();
    let stream2 = region.alloc_stream(2).unwrap();
    region
        .append_type_layout_metadata(&recovery_test_struct_layout(7))
        .unwrap();

    let target = encoded_object_publication_for_recovery_test(
        41,
        1,
        7,
        ObjectPayload::Struct(vec![ObjectValue::I32(1), ObjectValue::Ref(None)]),
    );
    let root = encoded_object_publication_for_recovery_test(
        42,
        1,
        7,
        ObjectPayload::Struct(vec![
            ObjectValue::I32(2),
            ObjectValue::Ref(Some(ObjectId { object_index: 41 })),
        ]),
    );

    append_committed_object_winner(&mut region, 1, stream1, 0, &target);
    append_committed_object_winner(&mut region, 2, stream2, 0, &root);

    let stream = region.alloc_stream(3).unwrap();
    append_committed_root_update_for_marker_test(
        &mut region,
        3,
        stream,
        0,
        ((crate::runtime::vm::PackedGranuleDomain::TGlobal as u64) << 60) | 1,
        1,
        &[Some(42)],
    );
    region
}

fn append_committed_root_update_for_marker_test(
    region: &mut crate::runtime::vm::block_region::VMemoryBlockRegion,
    stream_id: u32,
    stream: crate::runtime::vm::block_region::StreamCursor,
    block_seq: u32,
    logical_id: u64,
    version: u32,
    object_ids: &[Option<u64>],
) {
    #[cfg(not(feature = "transaction-address-offset"))]
    let payload = encode_root_object_refs_for_marker_test(object_ids);
    #[cfg(feature = "transaction-address-offset")]
    let payload = {
        let recovered = crate::runtime::vm::recover_region_for_test(region).unwrap();
        let slots = object_ids
            .iter()
            .map(|id| {
                id.map(|id| {
                    let winner = recovered
                        .winners
                        .iter()
                        .find(|winner| {
                            crate::runtime::vm::unpack_object_granule_id(winner.logical_id)
                                .is_ok_and(|(_, found)| found == id)
                        })
                        .context("fixture root target has no committed object")?;
                    let meta = region.view().block_meta(winner.data_block)?;
                    Ok::<_, crate::Error>((
                        ObjectId { object_index: id },
                        persist::DurableDataRecordPointer {
                            chunk_start_block: meta.chunk_start,
                            data_block: winner.data_block,
                            data_offset: winner.data_offset,
                            data_block_generation: meta.generation,
                            durable_region_index: 0,
                        },
                    ))
                })
                .transpose()
            })
            .collect::<Result<Vec<_>>>()
            .unwrap();
        persist::test_support::encode_root_slots_for_test(&slots).unwrap()
    };
    let record = TMemory::encode_publication_data_record(
        logical_id,
        version,
        crate::runtime::vm::PackedGranuleDomain::TGlobal as u16,
        0,
        &payload,
    )
    .unwrap();
    let location = region.append_data_record(stream, &record).unwrap();
    let log_block = region.alloc_log_block(stream_id, block_seq).unwrap();
    let entry = TMemory::publication_log_entry(
        logical_id,
        version,
        stream_id << 1,
        location.data_block,
        location.data_offset,
        0,
        true,
    )
    .unwrap();
    write_log_entry_for_recovery_test(region, log_block, entry);
}

fn encode_root_object_refs_for_marker_test(object_ids: &[Option<u64>]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for object_id in object_ids {
        let raw = PersistentObjectRefRaw::from_optional_object_index(*object_id)
            .unwrap()
            .as_raw();
        bytes.extend_from_slice(&raw.to_le_bytes());
    }
    bytes
}

fn allocate_persistent_linked_list_for_migrated_gc_test(
    objects: &mut ObjectTable,
    len: usize,
    gc_ref_base: u32,
) -> ObjectId {
    let mut head = None;
    for index in 0..len {
        let gc_ref = gc_ref_base
            .checked_add(u32::try_from(index).unwrap())
            .unwrap();
        let node = objects
            .allocate_persistent_struct_for_gc_ref(
                gc_ref,
                vec![
                    ObjectValue::Ref(head),
                    ObjectValue::I32(i32::try_from(index).unwrap()),
                ],
            )
            .unwrap();
        head = Some(node);
    }
    head.expect("linked-list test needs at least one node")
}

fn persistent_linked_list_sum_for_test(objects: &ObjectTable, head: ObjectId) -> i32 {
    let mut sum = 0;
    let mut current = Some(head);
    while let Some(object_id) = current {
        let payload = objects.payload(object_id).unwrap();
        let ObjectPayload::Struct(fields) = payload else {
            panic!("linked-list node must be a struct");
        };
        let [ObjectValue::Ref(next), ObjectValue::I32(value)] = fields.as_slice() else {
            panic!("linked-list node must have next and value fields");
        };
        sum += *value;
        current = *next;
    }
    sum
}

fn allocate_persistent_binary_tree_for_migrated_gc_test(
    objects: &mut ObjectTable,
    depth: u32,
    value: i32,
    next_gc_ref: &mut u32,
) -> Option<ObjectId> {
    if depth == 0 {
        return None;
    }
    let left = allocate_persistent_binary_tree_for_migrated_gc_test(
        objects,
        depth - 1,
        value * 2,
        next_gc_ref,
    );
    let right = allocate_persistent_binary_tree_for_migrated_gc_test(
        objects,
        depth - 1,
        value * 2 + 1,
        next_gc_ref,
    );
    let gc_ref = *next_gc_ref;
    *next_gc_ref = gc_ref.checked_add(1).unwrap();
    Some(
        objects
            .allocate_persistent_struct_for_gc_ref(
                gc_ref,
                vec![
                    ObjectValue::Ref(left),
                    ObjectValue::Ref(right),
                    ObjectValue::I32(value),
                ],
            )
            .unwrap(),
    )
}

fn persistent_binary_tree_sum_for_test(objects: &ObjectTable, root: Option<ObjectId>) -> i32 {
    let Some(object_id) = root else {
        return 0;
    };
    let payload = objects.payload(object_id).unwrap();
    let ObjectPayload::Struct(fields) = payload else {
        panic!("binary-tree node must be a struct");
    };
    let [
        ObjectValue::Ref(left),
        ObjectValue::Ref(right),
        ObjectValue::I32(value),
    ] = fields.as_slice()
    else {
        panic!("binary-tree node must have left, right, and value fields");
    };
    value
        + persistent_binary_tree_sum_for_test(objects, *left)
        + persistent_binary_tree_sum_for_test(objects, *right)
}

fn object_set<const N: usize>(objects: [ObjectId; N]) -> BTreeSet<ObjectId> {
    objects.into_iter().collect()
}

fn textbook_granule(index: u64) -> GranuleId {
    GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: index,
    }
}

#[test]
fn transaction_timestamp_helpers_use_transaction_id_order() {
    let older = TransactionId::from_raw(1);
    let younger = TransactionId::from_raw(2);

    assert_eq!(
        super::concurrency::timestamp_for_transaction_for_test(older),
        older
    );
    assert!(super::concurrency::is_older_for_test(older, younger));
    assert!(super::concurrency::is_younger_for_test(younger, older));
    assert!(!super::concurrency::is_older_for_test(younger, older));
    assert!(!super::concurrency::is_younger_for_test(older, younger));
}

#[test]
fn transaction_conflict_action_reports_abort_and_wait_targets() {
    let other = TransactionId::from_raw(2);

    assert_eq!(
        super::concurrency::TransactionConflictAction::Continue.aborted_transaction(),
        None
    );
    assert_eq!(
        super::concurrency::TransactionConflictAction::AbortOther(other).aborted_transaction(),
        Some(other)
    );
    assert_eq!(
        super::concurrency::TransactionConflictAction::WouldWait(other).aborted_transaction(),
        None
    );
    assert_eq!(
        super::concurrency::TransactionConflictAction::WouldWait(other).would_wait_owner(),
        Some(other)
    );
}

#[test]
fn transaction_concurrency_control_trait_covers_runtime_policy_contract() {
    fn expected_write_owner(
        expects_owner: bool,
        transaction: TransactionId,
    ) -> Option<TransactionId> {
        expects_owner.then_some(transaction)
    }

    fn granule(granule_index: u64) -> GranuleId {
        GranuleId::TMemory {
            instance: Some(1),
            memory_index: 0,
            granule_index,
        }
    }

    fn assert_contract<T: super::concurrency::ConcurrencyControl>(
        policy: &mut T,
        expects_write_owner: bool,
    ) {
        let direct_release_transaction = TransactionId::from_raw(1);
        let direct_release_read_granule = granule(0);
        let direct_release_write_granule = granule(1);

        policy
            .acquire_granule_read(direct_release_transaction, direct_release_read_granule, 1)
            .unwrap();
        policy
            .acquire_granule_write(direct_release_transaction, direct_release_write_granule, 1)
            .unwrap();
        assert!(
            policy
                .read_granules_for_transaction(direct_release_transaction)
                .contains(&direct_release_read_granule)
        );
        assert!(
            policy
                .write_granules_for_transaction(direct_release_transaction)
                .contains(&direct_release_write_granule)
        );
        assert_eq!(
            policy.owner_for_granule(direct_release_write_granule),
            expected_write_owner(expects_write_owner, direct_release_transaction)
        );

        policy.release_transaction(direct_release_transaction);

        assert!(
            policy
                .read_granules_for_transaction(direct_release_transaction)
                .is_empty()
        );
        assert_eq!(policy.owner_for_granule(direct_release_write_granule), None);

        let result_release_transaction = TransactionId::from_raw(2);
        let result_release_read_granule = granule(2);
        let result_release_write_granule = granule(3);

        policy
            .acquire_granule_read(result_release_transaction, result_release_read_granule, 1)
            .unwrap();
        policy
            .acquire_granule_write(result_release_transaction, result_release_write_granule, 1)
            .unwrap();
        policy.refresh_read_version(result_release_transaction, result_release_read_granule, 2);
        policy
            .validate_read(result_release_transaction, result_release_read_granule, 2)
            .unwrap();
        policy
            .validate_write(result_release_transaction, result_release_write_granule, 1)
            .unwrap();
        assert!(
            policy
                .read_granules_for_transaction(result_release_transaction)
                .contains(&result_release_read_granule)
        );
        assert!(
            policy
                .write_granules_for_transaction(result_release_transaction)
                .contains(&result_release_write_granule)
        );
        assert_eq!(
            policy.owner_for_granule(result_release_write_granule),
            expected_write_owner(expects_write_owner, result_release_transaction)
        );
        policy
            .commit_transaction_result(result_release_transaction)
            .unwrap();

        policy.release_transaction(result_release_transaction);

        assert!(
            policy
                .read_granules_for_transaction(result_release_transaction)
                .is_empty()
        );
        assert_eq!(policy.owner_for_granule(result_release_write_granule), None);
    }

    assert_contract(
        &mut ConcurrencyControlState::default(),
        !transaction_cc_is_ownerless_multiwriter(),
    );
}

#[test]
fn module_compilation_accepts_lifecycle_transaction_opcodes() {
    let engine = crate::Engine::default();
    transaction_test_module(&engine, "(module (tfunc (tfail (i32.const 0))))");
}

#[test]
fn native_transaction_local_lowering_preserves_declared_numeric_types() {
    let engine = crate::Engine::default();
    transaction_test_module(
        &engine,
        r#"
            (module
              (tfunc
                (local i64)
                (local.set 0 (i64.const -1))
                (drop (local.tee 0 (i64.const 7))))
              (tfunc
                (local v128)
                (local.set 0 (v128.const i32x4 1 2 3 4))
                (drop (local.tee 0 (v128.const i32x4 5 6 7 8)))))
        "#,
    );

    for invalid in [
        "(module (tfunc (local i64) (local.set 0 (i32.const -1))))",
        "(module (tfunc (local i64) (drop (local.tee 0 (i32.const -1)))))",
        "(module (tfunc (local v128) (local.set 0 (i32.const -1))))",
        "(module (tfunc (local v128) (drop (local.tee 0 (i32.const -1)))))",
    ] {
        let wasm = wat::parse_str(invalid).unwrap();
        let error = crate::Module::new(&engine, wasm).unwrap_err();
        assert!(format!("{error:?}").contains("type mismatch"), "{error:?}");
    }
}

#[test]
fn native_structured_transaction_controls_execute_handlers_and_exits() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $i64-block (func (param i64) (result i64)))

              (tfunc $abort_tfunc
                (tfail (i32.const 23)))

              (tfunc $nested_tblock_abort
                (tblock
                  ((tfail (i32.const 71)))
                  (else (drop))))

              (func (export "success") (result i32)
                (tblock (result i32)
                  ((i32.const 1))
                  (else (drop) (i32.const 2))))

              (func (export "abort") (result i32)
                (tblock (result i32)
                  ((tfail (i32.const 7)))
                  (else)))

              (func (export "nested-abort") (result i32)
                (tblock (result i32)
                  ((tblock (result i32)
                     ((tfail (i32.const 11)))
                     (else (drop) (i32.const 99))))
                  (else)))

              (func (export "ttry-success") (result i32)
                (ttry (result i32)
                  ((i32.const 3))
                  (else (drop) (i32.const 4))))

              (func (export "ttry-abort") (result i32)
                (ttry (result i32)
                  ((tcall $abort_tfunc) (i32.const 5))
                  (else)))

              (func (export "nested-ttry-abort") (result i32)
                (tblock (result i32)
                  ((ttry (result i32)
                     ((tfail (i32.const 51)))
                     (else (drop) (i32.const 52))))
                  (else)))

              (func (export "active-tblock-bypasses-handler") (result i32)
                (ttry (result i32)
                  ((tcall $nested_tblock_abort) (i32.const 72))
                  (else)))

              (func (export "ttry-does-not-start") (result i32)
                (drop
                  (ttry (result i32)
                    ((i32.const 61))
                    (else (drop) (i32.const 63))))
                (tblock (result i32)
                  ((tfail (i32.const 62)))
                  (else)))

              (func (export "parameter-abort") (result i64)
                (i64.const 55)
                (tblock (type $i64-block)
                  ((tfail (i32.const 7)))
                  (else (drop))))

              (func (export "branch") (result i32)
                (tblock $done (result i32)
                  ((i32.const 13) (br $done))
                  (else (drop) (i32.const 14))))

              (func (export "br-cleanup") (result i32)
                (drop
                  (tblock $done (result i32)
                    ((i32.const 15) (br $done))
                    (else (drop) (i32.const 16))))
                (tblock (result i32)
                  ((tfail (i32.const 17)))
                  (else)))

              (func (export "br-if-cleanup") (result i32)
                (drop
                  (tblock $done (result i32)
                    ((i32.const 31)
                     (i32.const 1)
                     (br_if $done)
                     (drop)
                     (i32.const 32))
                    (else (drop) (i32.const 34))))
                (tblock (result i32)
                  ((tfail (i32.const 33)))
                  (else)))

              (func (export "br-if-not-taken") (result i32)
                (tblock $done (result i32)
                  ((i32.const 35)
                   (i32.const 0)
                   (br_if $done)
                   (drop)
                   (tfail (i32.const 36)))
                  (else)))

              (func (export "br-table-cleanup") (result i32)
                (drop
                  (tblock $done (result i32)
                    ((i32.const 41)
                     (i32.const 0)
                     (br_table $done))
                    (else (drop) (i32.const 42))))
                (tblock (result i32)
                  ((tfail (i32.const 43)))
                  (else)))

              (func (export "br-table-mixed-targets") (param i32) (result i32)
                (tblock $done
                  ((block $inner
                     (local.get 0)
                     (br_table $inner $done))
                   (tfail (i32.const 81)))
                  (else (return)))
                (tblock (result i32)
                  ((tfail (i32.const 82)))
                  (else)))

              (func (export "return") (result i32)
                (tblock
                  ((i32.const 17) return)
                  (else (drop)))
                (i32.const 18))
            )
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();

    for (name, expected) in [
        ("success", 1),
        ("abort", 7),
        ("nested-abort", 11),
        ("ttry-success", 3),
        ("ttry-abort", 23),
        ("nested-ttry-abort", 51),
        ("active-tblock-bypasses-handler", 71),
        ("ttry-does-not-start", 62),
        ("branch", 13),
        ("br-cleanup", 17),
        ("br-if-cleanup", 33),
        ("br-if-not-taken", 36),
        ("br-table-cleanup", 43),
        ("return", 17),
    ] {
        let func = instance
            .get_typed_func::<(), i32>(&mut store, name)
            .unwrap();
        assert_eq!(func.call(&mut store, ()).unwrap(), expected, "{name}");
    }

    let parameter_abort = instance
        .get_typed_func::<(), i64>(&mut store, "parameter-abort")
        .unwrap();
    assert_eq!(parameter_abort.call(&mut store, ()).unwrap(), 55);

    let br_table_mixed_targets = instance
        .get_typed_func::<i32, i32>(&mut store, "br-table-mixed-targets")
        .unwrap();
    assert_eq!(br_table_mixed_targets.call(&mut store, 0).unwrap(), 81);
    assert_eq!(br_table_mixed_targets.call(&mut store, 1).unwrap(), 82);
}

#[test]
fn transaction_tblock_preserves_all_escaping_transaction_refs() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray i32))
              (func (export "run") (result i32)
                (local $first (tref $a))
                (local $second (tref $a))
                (local $third (tref $a))
                (tblock (result (tref $a) (tref $a) (tref $a))
                  ((tarray.new_fixed $a 1 (i32.const 11))
                   (tarray.new_fixed $a 1 (i32.const 13))
                   (tarray.new_fixed $a 1 (i32.const 17)))
                  (else
                    (drop)
                    (tref.null $a) (tref.cast (tref none $a))
                    (tref.null $a) (tref.cast (tref none $a))
                    (tref.null $a) (tref.cast (tref none $a))))
                (local.set $third)
                (local.set $second)
                (local.set $first)
                (tblock (result i32)
                  ((i32.add
                     (i32.add
                       (tarray.get $a (tref.cast_read (local.get $first)) (i32.const 0))
                       (tarray.get $a (tref.cast_read (local.get $second)) (i32.const 0)))
                     (tarray.get $a (tref.cast_read (local.get $third)) (i32.const 0))))
                  (else))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .unwrap();

    assert_eq!(run.call(&mut store, ()).unwrap(), 41);
}

#[test]
fn transaction_tblock_preserves_transaction_refs_on_all_control_exits() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray i32))
              (func $make_br (result (tref $a))
                (tblock $tx (result (tref $a))
                  ((tarray.new_fixed $a 1 (i32.const 11))
                   (br $tx))
                  (else
                    (drop)
                    (tref.null $a) (tref.cast (tref none $a)))))
              (func $make_br_if (result (tref $a))
                (tblock $tx (result (tref $a))
                  ((tarray.new_fixed $a 1 (i32.const 13))
                   (i32.const 1)
                   (br_if $tx)
                   (drop)
                   (tref.null $a) (tref.cast (tref none $a)))
                  (else
                    (drop)
                    (tref.null $a) (tref.cast (tref none $a)))))
              (func $make_br_table (result (tref $a))
                (tblock $tx (result (tref $a))
                  ((tarray.new_fixed $a 1 (i32.const 17))
                   (i32.const 0)
                   (br_table $tx))
                  (else
                    (drop)
                    (tref.null $a) (tref.cast (tref none $a)))))
              (func $make_return (result (tref $a))
                (tblock (result (tref $a))
                  ((tarray.new_fixed $a 1 (i32.const 19))
                   (return))
                  (else
                    (drop)
                    (tref.null $a) (tref.cast (tref none $a)))))
              (func (export "run") (result i32)
                (local $a0 (tref $a))
                (local $a1 (tref $a))
                (local $a2 (tref $a))
                (local $a3 (tref $a))
                (local.set $a0 (call $make_br))
                (local.set $a1 (call $make_br_if))
                (local.set $a2 (call $make_br_table))
                (local.set $a3 (call $make_return))
                (tblock (result i32)
                  ((i32.add
                     (i32.add
                       (tarray.get $a (tref.cast_read (local.get $a0)) (i32.const 0))
                       (tarray.get $a (tref.cast_read (local.get $a1)) (i32.const 0)))
                     (i32.add
                       (tarray.get $a (tref.cast_read (local.get $a2)) (i32.const 0))
                       (tarray.get $a (tref.cast_read (local.get $a3)) (i32.const 0)))))
                  (else))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .unwrap();

    assert_eq!(run.call(&mut store, ()).unwrap(), 60);
}

#[test]
fn transaction_typed_reference_branches_cleanup_owning_tblock() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray i32))

              (func (export "null") (result i32)
                (tblock $first
                  ((drop (br_on_tnull $first (tref.null tany))))
                  (else (drop)))
                (tblock (result i32)
                  ((tfail (i32.const 7)) (i32.const -1))
                  (else (drop) (i32.const 42))))

              (func (export "non-null") (result i32)
                (drop
                  (tblock $first (result (tref ti31))
                    ((br_on_tnon_null $first (tref.ti31 (i32.const 1)))
                     unreachable)
                    (else (drop) (tref.ti31 (i32.const 0)))))
                (tblock (result i32)
                  ((tfail (i32.const 7)) (i32.const -1))
                  (else (drop) (i32.const 42))))

              (func (export "cast") (result i32)
                (drop
                  (tblock $first (result (tref ti31))
                    ((br_on_tcast $first tanyref (tref ti31)
                       (tref.ti31 (i32.const 1)))
                     unreachable)
                    (else (drop) (tref.ti31 (i32.const 0)))))
                (tblock (result i32)
                  ((tfail (i32.const 7)) (i32.const -1))
                  (else (drop) (i32.const 42))))

              (func (export "cast-fail") (result i32)
                (drop
                  (tblock $first (result tanyref)
                    ((br_on_tcast_fail $first tanyref (tref $a)
                       (tref.ti31 (i32.const 1)))
                     unreachable)
                    (else (drop) (tref.null tany))))
                (tblock (result i32)
                  ((tfail (i32.const 7)) (i32.const -1))
                  (else (drop) (i32.const 42)))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();

    for name in ["null", "non-null", "cast", "cast-fail"] {
        let run = instance
            .get_typed_func::<(), i32>(&mut store, name)
            .unwrap();
        assert_eq!(run.call(&mut store, ()).unwrap(), 42, "{name}");
    }
}

#[test]
fn transaction_typed_reference_branches_preserve_aggregate_results() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray i32))

              (func $non-null (result (tref $a))
                (tblock $tx (result (tref $a))
                  ((br_on_tnon_null $tx
                     (tarray.new_fixed $a 1 (i32.const 11)))
                   unreachable)
                  (else
                    (drop)
                    (tref.null $a) (tref.cast (tref none $a)))))

              (func $cast (result (tref $a))
                (tblock $tx (result (tref $a))
                  ((br_on_tcast $tx tanyref (tref $a)
                     (tarray.new_fixed $a 1 (i32.const 13)))
                   unreachable)
                  (else
                    (drop)
                    (tref.null $a) (tref.cast (tref none $a)))))

              (func $cast-fail (result tanyref)
                (tblock $tx (result tanyref)
                  ((br_on_tcast_fail $tx tanyref (tref ti31)
                     (tarray.new_fixed $a 1 (i32.const 17)))
                   unreachable)
                  (else (drop) (tref.null tany))))

              (func (export "run") (result i32)
                (local $a0 (tref $a))
                (local $a1 (tref $a))
                (local $a2 (tref $a))
                (local.set $a0 (call $non-null))
                (local.set $a1 (call $cast))
                (local.set $a2 (tref.cast (tref $a) (call $cast-fail)))
                (tblock (result i32)
                  ((i32.add
                     (i32.add
                       (tarray.get $a (tref.cast_read (local.get $a0)) (i32.const 0))
                       (tarray.get $a (tref.cast_read (local.get $a1)) (i32.const 0)))
                     (tarray.get $a (tref.cast_read (local.get $a2)) (i32.const 0))))
                  (else))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .unwrap();

    assert_eq!(run.call(&mut store, ()).unwrap(), 41);
}

#[test]
fn transaction_tblock_restores_locals_on_failure() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (func (export "run") (result i32)
                (local $value i32)
                (tblock
                  ((local.set $value (i32.const 1))
                   (tfail (i32.const 7)))
                  (else (drop)))
                (local.get $value)))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .unwrap();

    assert_eq!(run.call(&mut store, ()).unwrap(), 0);
}

#[test]
fn transaction_uncaught_failure_crosses_host_boundary() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tfunc (export "run") (result i32)
                (tfail (i32.const 7))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .unwrap();

    let error = format!("{:?}", run.call(&mut store, ()).unwrap_err());
    assert!(error.contains("uncaught transaction failure"), "{error}");
}

#[test]
fn transaction_scheduled_failure_does_not_leak_into_restored_outer_tblock() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tfunc $run-scheduled (import "" "run-scheduled") (result i32))
              (tfunc (export "fail") (result i32)
                (tfail (i32.const 7)))
              (func (export "run") (result i32)
                (tblock (result i32)
                  ((tcall $run-scheduled))
                  (else))))
        "#,
    );
    let mut store = crate::Store::new(&engine, None::<crate::Func>);
    let mut linker: crate::Linker<Option<crate::Func>> = crate::Linker::new(&engine);
    linker
        .func_wrap(
            "",
            "run-scheduled",
            |mut caller: crate::Caller<'_, Option<crate::Func>>| -> Result<i32> {
                let fail = caller
                    .data()
                    .as_ref()
                    .context("fail export was not installed")?
                    .clone();
                let previous = caller.transaction_spectest_enter_tid(2)?;
                let call = fail.typed::<(), i32>(&caller)?.call(&mut caller, ());
                caller.transaction_spectest_restore_tid(previous)?;
                Ok(if call.is_err() { 33 } else { 44 })
            },
        )
        .unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    let fail = instance.get_func(&mut store, "fail").unwrap();
    *store.data_mut() = Some(fail);
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .unwrap();

    assert_eq!(run.call(&mut store, ()).unwrap(), 33);
}

#[test]
fn transaction_tblock_preserves_unpermissioned_transaction_local() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray i32))
              (func (export "run") (result i32)
                (local $array (tref null $a))
                (tblock
                  ((local.set $array
                     (tarray.new_fixed $a 1 (i32.const 42))))
                  (else (drop)))
                (tblock (result i32)
                  ((tarray.get $a
                     (tref.cast_read (local.get $array))
                     (i32.const 0)))
                  (else (drop) (i32.const -1)))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .unwrap();

    assert_eq!(run.call(&mut store, ()).unwrap(), 42);
}

#[test]
fn transaction_tblock_clears_permissioned_transaction_local_on_success() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray i32))
              (func (export "run") (result i32)
                (local $array (tref null read $a))
                (tblock
                  ((local.set $array
                     (tref.cast_read
                       (tarray.new_fixed $a 1 (i32.const 42)))))
                  (else (drop)))
                (tref.is_null (local.get $array))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .unwrap();

    assert_eq!(run.call(&mut store, ()).unwrap(), 1);
}

#[test]
fn transaction_tblock_clears_permissioned_locals_on_successful_exits() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    for permission in ["read", "write"] {
        for exit in [
            "",
            "(br $tx)",
            "(br_if $tx (i32.const 1))",
            "(br_table $tx $tx (i32.const 0))",
            "(br $outer)",
            "(block (br $tx))",
            "(tblock $joined ((br $joined)) (else (drop)))
             (drop (tarray.get $a (local.get $permissioned) (i32.const 0)))",
        ] {
            let wat = format!(
                r#"
                    (module
                      (type $a (tarray (mut i32)))
                      (func (export "run") (result i32 i32)
                        (local $survivor (tref null $a))
                        (local $permissioned (tref null {permission} $a))
                        (block $outer
                          (tblock $tx
                            ((local.set $survivor
                               (local.tee $permissioned
                                 (tarray.new_fixed $a 1 (i32.const 42))))
                             {exit})
                            (else (drop))))
                        (tref.is_null (local.get $permissioned))
                        (tblock (result i32)
                          ((tarray.get $a
                             (tref.cast_read (local.get $survivor))
                             (i32.const 0)))
                          (else (drop) (i32.const -1)))))
                "#,
            );
            let module = transaction_test_module(&engine, &wat);
            let mut store = crate::Store::new(&engine, ());
            let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
            let run = instance
                .get_typed_func::<(), (i32, i32)>(&mut store, "run")
                .unwrap();

            assert_eq!(
                run.call(&mut store, ()).unwrap(),
                (1, 42),
                "permission={permission}, exit={exit:?}",
            );
        }
    }
}

#[test]
fn transaction_tblock_permission_aliases_survive_without_authority() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $Foo (tstruct
                (field $next (mut (tref null $Foo)))
                (field $value (mut i32))))
              (func (export "run") (result i32 i32 i32 i32)
                (local $x (tref null $Foo))
                (local $alias (tref null $Foo))
                (local $z (tref null $Foo))
                (local $tmp (tref null write $Foo))
                (tblock
                  ((local.set $x
                     (local.tee $tmp (tstruct.new_default $Foo)))
                   (local.set $alias (local.get $x))
                   (tstruct.set $Foo $next (local.get $tmp)
                     (tstruct.new $Foo (tref.null $Foo) (i32.const 42))))
                  (else (drop)))
                (tref.is_null (local.get $tmp))
                (tref.eq (local.get $x) (local.get $alias))
                (tblock
                  ((local.set $z
                     (tstruct.get $Foo $next
                       (tref.cast_read (local.get $x))))
                   (tstruct.set $Foo $next
                     (tref.cast_write (local.get $x))
                     (tref.null $Foo)))
                  (else (drop)))
                (tblock (result i32)
                  ((tref.is_null
                     (tstruct.get $Foo $next
                       (tref.cast_read (local.get $alias)))))
                  (else (drop) (i32.const -1)))
                (tblock (result i32)
                  ((tstruct.get $Foo $value
                     (tref.cast_read (local.get $z))))
                  (else (drop) (i32.const -1)))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let run = instance
        .get_typed_func::<(), (i32, i32, i32, i32)>(&mut store, "run")
        .unwrap();

    assert_eq!(run.call(&mut store, ()).unwrap(), (1, 1, 1, 42));
}

#[test]
fn transaction_tblock_permissioned_locals_restore_on_abort() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray (mut i32)))
              (func (export "run") (result i32 i32 i32 i32)
                (local $survivor (tref null $a))
                (local $original (tref null $a))
                (local $reader (tref null read $a))
                (local $writer (tref null write $a))
                (tblock
                  ((local.set $survivor
                     (tarray.new_fixed $a 1 (i32.const 42))))
                  (else (drop)))
                (local.set $original (local.get $survivor))
                (tblock
                  ((local.set $survivor
                     (local.tee $writer
                       (tarray.new_fixed $a 1 (i32.const 99))))
                   (local.set $reader (local.get $writer))
                   (tfail (i32.const 7)))
                  (else (drop)))
                (tref.is_null (local.get $reader))
                (tref.is_null (local.get $writer))
                (tref.eq (local.get $survivor) (local.get $original))
                (tblock (result i32)
                  ((tarray.get $a
                     (tref.cast_read (local.get $survivor)) (i32.const 0)))
                  (else (drop) (i32.const -1)))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let run = instance
        .get_typed_func::<(), (i32, i32, i32, i32)>(&mut store, "run")
        .unwrap();

    assert_eq!(run.call(&mut store, ()).unwrap(), (1, 1, 1, 42));
}

#[test]
fn transaction_permission_validation_rejects_access_without_authority() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    for body in [
        "(drop (tstruct.get $Foo 0 (local.get $none)))",
        "(tstruct.set $Foo 0 (local.get $none) (i32.const 1))",
        "(tstruct.set $Foo 0 (local.get $reader) (i32.const 1))",
        "(local.set $writer (local.tee $none (tstruct.new_default $Foo)))",
    ] {
        let wat = format!(
            r#"
                (module
                  (type $Foo (tstruct (field (mut i32))))
                  (func
                    (local $none (tref null $Foo))
                    (local $reader (tref null read $Foo))
                    (local $writer (tref null write $Foo))
                    (tblock ({body}) (else (drop)))))
            "#,
        );
        let wasm = wat::parse_str(&wat).unwrap();
        let error = crate::Module::new(&engine, wasm).unwrap_err();
        assert!(
            format!("{error:?}").contains("type mismatch"),
            "body={body}, error={error:?}",
        );
    }
}

#[test]
fn transaction_permission_identity_lifecycle_matrix() {
    fn recovered_slots(record: &[u8]) -> Vec<ObjectValue> {
        let payload = &record[record.len() - 3 * 20..];
        payload
            .chunks_exact(20)
            .map(|slot| {
                ObjectValueAbi::from_parts(
                    u32::from_le_bytes(slot[0..4].try_into().unwrap()),
                    u64::from_le_bytes(slot[4..12].try_into().unwrap()),
                    u64::from_le_bytes(slot[12..20].try_into().unwrap()),
                )
                .unwrap()
                .to_object_value()
                .unwrap()
            })
            .collect()
    }
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    for durable in [false, true] {
        for abort_code in [None, Some(0), Some(7)] {
            for exit in [
                "",
                "(br $tx)",
                "(br_if $tx (i32.const 1))",
                "(br_table $tx $tx (i32.const 0))",
                "(br $outer)",
                "(tblock $joined ((br $joined)) (else (drop)))
                 (drop (tstruct.get $Node $value (local.get $writer)))",
            ] {
                let failure = abort_code
                    .map(|code| format!("(tfail (i32.const {code}))"))
                    .unwrap_or_default();
                let wat = format!(
                    r#"
                    (module
                      (type $Node (tstruct
                        (field $next (mut (tref null $Node)))
                        (field $alias (mut (tref null $Node)))
                        (field $value (mut i32))))
                      (type $References (tarray (mut (tref null $Node))))
                      (import "test" "collect" (func $collect))
                      (pglobal $root (mut (tref null $Node)) (tref.null $Node))
                      (pglobal $roots (mut (tref null $References)) (tref.null $References))
                      (func (export "run") (result i32 i32 i32 i32 i32 i32 i32 i32 i32)
                        (local $current (tref null $Node))
                        (local $original (tref null $Node))
                        (local $child (tref null $Node))
                        (local $references (tref null $References))
                        (local $reader (tref null read $Node))
                        (local $writer (tref null write $Node))
                        (block $outer
                          (tblock $tx
                            ((local.set $current (local.tee $writer
                               (tstruct.new $Node (tref.null $Node) (tref.null $Node) (i32.const 10))))
                             (local.set $child (tstruct.new $Node
                               (local.get $current) (local.get $current) (i32.const 20)))
                             (tstruct.set $Node $next (local.get $writer) (local.get $child))
                             (tstruct.set $Node $alias (local.get $writer) (local.get $child))
                             (local.set $references (tarray.new_fixed $References 3
                               (local.get $current) (local.get $child) (local.get $child)))
                             (tglobal.set $root (local.get $current))
                             (tglobal.set $roots (local.get $references))
                             {exit})
                            (else (drop))))
                        (local.set $original (local.get $current))
                        (tblock
                          ((local.set $reader (tref.cast_read (local.get $original)))
                           (local.set $writer (tref.cast_write (local.get $original)))
                           (tstruct.set $Node $value (local.get $writer) (i32.const 99))
                           (tstruct.set $Node $next (local.get $writer) (tref.null $Node))
                           (tstruct.set $Node $value (tref.cast_write (local.get $child)) (i32.const 21))
                           (local.set $current (tstruct.new $Node
                             (local.get $child) (local.get $child) (i32.const 77)))
                           (tarray.set $References (tref.cast_write (local.get $references))
                             (i32.const 0) (local.get $current))
                           (tglobal.set $root (local.get $current))
                           {failure})
                          (else (drop)))
                        (call $collect)
                        (tref.is_null (local.get $reader))
                        (tref.is_null (local.get $writer))
                        (tblock (result i32 i32 i32 i32 i32 i32 i32)
                          ((tref.eq (tglobal.get $root)
                             (tarray.get $References (tref.cast_read (tglobal.get $roots)) (i32.const 0)))
                           (i32.and
                             (i32.and
                               (tref.eq (local.get $child)
                                 (tarray.get $References (tref.cast_read (local.get $references)) (i32.const 1)))
                               (tref.eq (local.get $child)
                                 (tarray.get $References (tref.cast_read (local.get $references)) (i32.const 2))))
                             (i32.and
                               (tref.eq (local.get $child)
                                 (tstruct.get $Node $alias (tref.cast_read (local.get $original))))
                               (tref.eq (local.get $original)
                                 (tstruct.get $Node $next (tref.cast_read (local.get $child))))))
                           (tstruct.get $Node $value (tref.cast_read (local.get $original)))
                           (tstruct.get $Node $value (tref.cast_read (local.get $child)))
                           (tstruct.get $Node $value (tref.cast_read (tglobal.get $root)))
                           (tref.eq (local.get $current) (local.get $original))
                           (tref.is_null (tstruct.get $Node $next (tref.cast_read (local.get $original)))))
                          (else (drop) (i32.const -1) (i32.const -1) (i32.const -1)
                            (i32.const -1) (i32.const -1) (i32.const -1) (i32.const -1)))
                        (tblock
                          ((drop (tref.cast_write (tglobal.get $root)))
                           (drop (tref.cast_write (local.get $original)))
                           (drop (tref.cast_write (local.get $child)))
                           (drop (tref.cast_write (tglobal.get $roots))))
                          (else (drop) (unreachable)))))
                "#
                );
                let module = transaction_test_module(&engine, &wat);
                let directory = tempfile::tempdir().unwrap();
                let log = directory.path().join("identity.txlog");
                let mut store = crate::Store::new(&engine, ());
                if durable {
                    store
                        .transaction_create_file_backed_storage_for_test(
                            directory.path().join("identity.tmemory"),
                            log.clone(),
                            64,
                        )
                        .unwrap();
                }
                let collect = crate::Func::wrap(
                    &mut store,
                    |mut caller: crate::Caller<'_, ()>| -> crate::Result<()> {
                        {
                            let mut roots = crate::RootScope::new(&mut caller);
                            for index in 0..16 {
                                let _garbage = crate::ExternRef::new(&mut roots, index)?;
                            }
                        }
                        caller.gc(None)?;
                        Ok(())
                    },
                );
                let instance =
                    crate::Instance::new(&mut store, &module, &[collect.into()]).unwrap();
                let run = instance
                    .get_typed_func::<(), (i32, i32, i32, i32, i32, i32, i32, i32, i32)>(
                        &mut store, "run",
                    )
                    .unwrap();
                let expected = if abort_code.is_some() {
                    (1, 1, 1, 1, 10, 20, 10, 1, 0)
                } else {
                    (1, 1, 1, 1, 99, 21, 77, 0, 1)
                };
                for repetition in 0..3 {
                    assert_eq!(
                        run.call(&mut store, ()).unwrap(),
                        expected,
                        "durable={durable}, abort={abort_code:?}, exit={exit:?}, repetition={repetition}"
                    );
                    assert!(
                        store
                            .as_store_opaque()
                            .transaction_state()
                            .active_transaction()
                            .is_none()
                    );
                }
                // Guest calls and all permission-local checks have completed.
                // Release the Store's execution owner before fresh disk recovery.
                drop(store);
                if durable {
                    let recovered =
                        crate::runtime::vm::block_region::reopen_and_recover_file_backed_region(
                            &log,
                        )
                        .unwrap();
                    assert_eq!(recovered.root_object_ids.len(), 2);
                    assert!(recovered.object_winners.len() >= 3);
                    for root in &recovered.root_object_ids {
                        assert!(
                            recovered
                                .object_winners
                                .iter()
                                .any(|winner| winner.object_id == *root)
                        );
                    }
                    let array = recovered
                        .object_winners
                        .iter()
                        .find(|winner| {
                            recovered.root_object_ids.contains(&winner.object_id)
                                && winner.record_bytes.len() == 40 + 3 * 20
                        })
                        .unwrap();
                    let references = recovered_slots(&array.record_bytes);
                    assert_eq!(references[1], references[2]);
                    let ObjectValue::Ref(Some(root)) = references[0] else {
                        panic!("missing recovered array root");
                    };
                    let ObjectValue::Ref(Some(child)) = references[1] else {
                        panic!("missing recovered shared child");
                    };
                    assert!(recovered.root_object_ids.contains(&root.object_index));
                    let root_record = recovered
                        .object_winners
                        .iter()
                        .find(|winner| winner.object_id == root.object_index)
                        .unwrap();
                    let root_fields = recovered_slots(&root_record.record_bytes);
                    assert_eq!(root_fields[1], ObjectValue::Ref(Some(child)));
                    assert_eq!(root_fields[2], ObjectValue::I32(expected.6));
                    let child_record = recovered
                        .object_winners
                        .iter()
                        .find(|winner| winner.object_id == child.object_index)
                        .unwrap();
                    let child_fields = recovered_slots(&child_record.record_bytes);
                    assert_eq!(child_fields[2], ObjectValue::I32(expected.5));
                    assert_eq!(child_fields[0], child_fields[1]);
                    let ObjectValue::Ref(Some(original)) = child_fields[0] else {
                        panic!("missing recovered back-reference");
                    };
                    let original_record = recovered
                        .object_winners
                        .iter()
                        .find(|winner| winner.object_id == original.object_index)
                        .unwrap();
                    let original_fields = recovered_slots(&original_record.record_bytes);
                    assert_eq!(original_fields[1], ObjectValue::Ref(Some(child)));
                    assert_eq!(original_fields[2], ObjectValue::I32(expected.4));
                    assert_eq!(
                        original_fields[0],
                        if abort_code.is_some() {
                            ObjectValue::Ref(Some(child))
                        } else {
                            ObjectValue::Ref(None)
                        }
                    );
                    assert_eq!(root == original, abort_code.is_some());
                }
            }
        }
    }
}

#[test]
fn transaction_permission_validation_rejects_array_access_and_widening() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    for body in [
        "(drop (tarray.get $Items (local.get $none) (i32.const 0)))",
        "(tarray.set $Items (local.get $none) (i32.const 0) (i32.const 1))",
        "(tarray.set $Items (local.get $reader) (i32.const 0) (i32.const 1))",
        "(tarray.fill $Items (local.get $reader) (i32.const 0) (i32.const 1) (i32.const 1))",
        "(tarray.copy $Items $Items (local.get $reader) (i32.const 0) (local.get $reader) (i32.const 0) (i32.const 1))",
        "(local.set $writer (local.get $none))",
        "(local.set $writer (local.get $reader))",
    ] {
        let wat = format!(
            r#"(module
            (type $Items (tarray (mut i32)))
            (func
                (local $none (tref null $Items))
                (local $reader (tref null read $Items))
                (local $writer (tref null write $Items))
                (tblock ({body}) (else (drop)))))"#
        );
        let error = crate::Module::new(&engine, wat::parse_str(wat).unwrap()).unwrap_err();
        assert!(
            format!("{error:?}").contains("type mismatch"),
            "body={body}, error={error:?}"
        );
    }
}

#[test]
fn transaction_nested_tblock_reuses_outer_permissioned_local_without_reacquiring() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray i32))
              (func (export "run") (result i32)
                (local $array (tref null read $a))
                (tblock (result i32)
                  ((local.set $array
                     (tref.cast_read
                       (tarray.new_fixed $a 1 (i32.const 42))))
                   (tblock (result i32)
                     ((tarray.get $a (local.get $array) (i32.const 0)))
                     (else (drop) (i32.const -1))))
                  (else (drop) (i32.const -2)))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .unwrap();

    assert_eq!(run.call(&mut store, ()).unwrap(), 42);
}

#[test]
fn transaction_new_owning_tblock_handles_write_conflicts_and_snapshot_reads() {
    for (persistent, permission) in [
        (false, "read"),
        (false, "write"),
        (true, "read"),
        (true, "write"),
    ] {
        let publish = if persistent {
            "(tglobal.set $root (local.get $array))"
        } else {
            ""
        };
        let mut config = crate::Config::new();
        config.wasm_gc(true);
        let engine = crate::Engine::new(&config).unwrap();
        let module = transaction_test_module(
            &engine,
            &format!(
                r#"
            (module
              (type $a (tarray i32))
              (import "" "suspend-owner"
                (func $suspend-owner (param (tref null $a))))
              (pglobal $root (mut (tref null $a)) (tref.null $a))
              (tfunc (export "take-write") (param (tref null $a))
                (drop (tref.cast_write (tref.as_non_null (local.get 0)))))
              (func (export "run") (result i32)
                (local $array (tref null $a))
                (tblock $first
                  ((local.set $array
                     (tarray.new_fixed $a 1 (i32.const 42)))
                   {publish}
                   (br $first))
                  (else (drop)))
                (call $suspend-owner (local.get $array))
                (tblock (result i32)
                  ((tarray.get $a
                     (tref.cast_{permission} (local.get $array)) (i32.const 0)))
                  (else))))
        "#
            ),
        );
        let import_ty = match module.imports().next().unwrap().ty() {
            crate::ExternType::Func(ty) => ty,
            other => panic!("expected function import, found {other:?}"),
        };
        let mut store = crate::Store::new(&engine, None::<crate::Func>);
        let mut linker: crate::Linker<Option<crate::Func>> = crate::Linker::new(&engine);
        linker
            .func_new(
                "",
                "suspend-owner",
                import_ty,
                |mut caller, params, _results| {
                    let take_write = caller
                        .data()
                        .as_ref()
                        .context("take-write export was not installed")?
                        .clone();
                    let previous = caller.transaction_spectest_enter_tid(2)?;
                    let call = take_write.call(&mut caller, params, &mut []);
                    let restore = caller.transaction_spectest_restore_tid(previous);
                    call?;
                    restore
                },
            )
            .unwrap();
        let instance = linker.instantiate(&mut store, &module).unwrap();
        let take_write = instance.get_func(&mut store, "take-write").unwrap();
        *store.data_mut() = Some(take_write);
        let run = instance
            .get_typed_func::<(), i32>(&mut store, "run")
            .unwrap();

        // Ownerless policies record versions instead of excluding another
        // transaction on permission acquisition. The suspended writer has not
        // changed or committed the value, so either permission can still read 42.
        let expected = if transaction_cc_is_ownerless_multiwriter()
            || (persistent && <super::visibility::SelectedVisibility as super::visibility::Visibility>::MULTIVERSION && permission == "read")
        {
            42
        } else {
            0
        };
        assert_eq!(
            run.call(&mut store, ()).unwrap(),
            expected,
            "persistent={persistent}, {permission}"
        );
    }
}

#[test]
fn module_compilation_accepts_transaction_data_helper_lowering() {
    let engine = crate::Engine::default();
    transaction_test_module(
        &engine,
        "(module (tmemory 1) (tfunc (result i32) (i32.tload (i32.const 0))))",
    );
}

#[test]
fn transaction_tarray_new_data_reads_tdata_at_byte_offset() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray (mut i16)))
              (data $ordinary "\aa\bb\cc\dd\ee")
              (tdata $transactional "\00\01\02\03\04")
              (tfunc (export "read") (result i32)
                (local $a (tref $a))
                (local.set $a
                  (tarray.new_data $a $transactional (i32.const 1) (i32.const 2)))
                (tarray.get_u $a (tref.cast_read (local.get $a)) (i32.const 0))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 0x0201);
}

#[test]
fn transaction_tarray_init_data_reads_tdata_at_byte_offset() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray (mut i16)))
              (data $ordinary "\aa\bb\cc\dd\ee")
              (tdata $transactional "\00\01\02\03\04")
              (tfunc (export "read") (result i32)
                (local $a (tref $a))
                (local.set $a (tarray.new_default $a (i32.const 2)))
                (tarray.init_data $a $transactional
                  (tref.cast_write (local.get $a))
                  (i32.const 0)
                  (i32.const 1)
                  (i32.const 2))
                (tarray.get_u $a (tref.cast_read (local.get $a)) (i32.const 1))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 0x0403);
}

#[test]
fn transaction_tarray_new_elem_reads_telem_namespace() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $bytes (tarray i8))
              (type $vectors (tarray (tref $bytes)))
              (telem $transactional (tref $bytes)
                (tarray.new $bytes (i32.const 7) (i32.const 1))
                (tarray.new_fixed $bytes 2 (i32.const 11) (i32.const 13)))
              (tfunc (export "read") (result i32)
                (local $vectors (tref $vectors))
                (local.set $vectors
                  (tarray.new_elem $vectors $transactional (i32.const 0) (i32.const 2)))
                (tarray.get_u $bytes
                  (tref.cast_read
                    (tarray.get $vectors
                      (tref.cast_read (local.get $vectors))
                      (i32.const 1)))
                  (i32.const 1))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 13);
}

/// A `tarray` of function references filled from an element segment reads
/// its functions back, under every addressing mode. An element segment's
/// slots are untyped `ValRaw` words; a function reference is a native
/// pointer, which an offset word decoder must leave to the ordinary
/// live-reference resolution rather than refuse
/// (`ReferenceAddressing::live_ref_value`). An array can hold a function
/// with a durable identity, which a Store with checked storage registers for
/// every escaping function of its module.
#[test]
fn transaction_tarray_of_funcref_filled_from_telem_reads_back() {
    let directory = tempfile::tempdir().unwrap();
    let mut config = crate::Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $sig (tfunc (result i32)))
              (type $f (tarray (mut (tref null $sig))))
              (tfunc $seven (type $sig) (i32.const 7))
              (telem $e (tref null $sig) (tref.tfunc $seven) (tref.null $sig))
              (tfunc $read (param $a (tref $f)) (result i32)
                (block $null
                  (drop (br_on_tnull $null
                    (tarray.get $f (tref.cast_read (local.get $a)) (i32.const 1))))
                  (return (i32.const -1)))
                (i32.add
                  (tcall_ref $sig
                    (tarray.get $f (tref.cast_read (local.get $a)) (i32.const 0)))
                  (i32.const 10)))
              (tfunc (export "new_elem") (result i32)
                (tcall $read (tarray.new_elem $f $e (i32.const 0) (i32.const 2))))
              (tfunc (export "init_elem") (result i32)
                (local $a (tref $f))
                (local.set $a (tarray.new_default $f (i32.const 2)))
                (tarray.init_elem $f $e
                  (tref.cast_write (local.get $a))
                  (i32.const 0)
                  (i32.const 0)
                  (i32.const 2))
                (tcall $read (local.get $a))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    store
        .configure_transaction_components(
            &module,
            &crate::TransactionComponentConfig::new(crate::TransactionStorageConfig::FileBacked {
                memory_path: directory.path().join("memory"),
                log_path: directory.path().join("log"),
                mode: crate::TransactionStorageMode::Create { log_blocks: 128 },
            }),
        )
        .unwrap();
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    for name in ["new_elem", "init_elem"] {
        let read = instance
            .get_typed_func::<(), i32>(&mut store, name)
            .unwrap();
        assert_eq!(read.call(&mut store, ()).unwrap(), 17, "{name}");
    }
}

/// N3: a guest array length is checked against the object heap's limits
/// before anything is allocated. `u32::MAX` is refused at once by the default
/// limits (its record exceeds every storage's record limit), and under a small
/// configured heap the first length over the limit traps at the constructor,
/// while one at the limit is built. Nothing large is allocated: the refused
/// lengths never reach an allocation.
#[test]
fn transaction_tarray_constructors_refuse_lengths_the_heap_cannot_hold() {
    use super::object_heap::{ObjectHeap, ObjectHeapLimits};
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray (mut i32)))
              (tfunc (export "new") (param i32) (result i32)
                (tarray.len (tarray.new $a (i32.const 7) (local.get 0))))
              (tfunc (export "new_default") (param i32) (result i32)
                (tarray.len (tarray.new_default $a (local.get 0)))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let constructors = ["new", "new_default"].map(|name| {
        instance
            .get_typed_func::<u32, u32>(&mut store, name)
            .unwrap()
    });
    let refused = |result: Result<u32>| {
        let error = format!("{:?}", result.expect_err("the length was admitted"));
        assert!(
            error.contains("object heap array record limit reached"),
            "{error}"
        );
    };
    for constructor in &constructors {
        assert_eq!(constructor.call(&mut store, 3).unwrap(), 3);
        refused(constructor.call(&mut store, u32::MAX));
    }

    store.transaction_object_table_mut().heap = ObjectHeap::with_limits(ObjectHeapLimits {
        max_volatile_bytes: 40 + 100 * 20,
        ..Default::default()
    })
    .unwrap();
    for constructor in &constructors {
        assert_eq!(constructor.call(&mut store, 100).unwrap(), 100);
        refused(constructor.call(&mut store, 101));
    }

    // The constant-expression (static) constructor runs at instantiation.
    let statics = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray (mut i32)))
              (pglobal (tref null $a) (tarray.new_default $a (i32.const -1))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let error = format!(
        "{:?}",
        crate::Instance::new(&mut store, &statics, &[]).expect_err("a u32::MAX static array")
    );
    assert!(
        error.contains("object heap array record limit reached"),
        "{error}"
    );
}

#[test]
fn module_compilation_rejects_transaction_load_on_ordinary_memory() {
    let error =
        wat::parse_str("(module (memory $m 1) (tfunc (result i32) (i32.tload $m (i32.const 0))))")
            .unwrap_err()
            .to_string();
    assert!(error.contains("unknown tmemory"), "{error}");
}

#[test]
fn module_compilation_accepts_transaction_store_helper_lowering() {
    let engine = crate::Engine::default();
    transaction_test_module(
        &engine,
        "(module (tmemory 1) (tfunc (i32.tstore (i32.const 0) (i32.const 42))))",
    );
}

transaction_global_test! {
fn module_compilation_accepts_transaction_global_get_helper_lowering(transaction_test_module) {
    let engine = crate::Engine::default();
    transaction_test_module(
        &engine,
        "(module (tglobal i32 (i32.const 0)) (tfunc (result i32) (tglobal.get 0)))",
    );
}
}

#[test]
fn module_compilation_rejects_transaction_global_get_on_ordinary_global() {
    let engine = crate::Engine::default();
    let wasm = [
        0x00, 0x61, 0x73, 0x6d, // magic
        0x01, 0x00, 0x00, 0x00, // version
        0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f, // type section
        0x03, 0x02, 0x01, 0x00, // function section
        0x06, 0x06, 0x01, 0x7f, 0x00, 0x41, 0x00, 0x0b, // ordinary global section
        0x0a, 0x07, 0x01, 0x05, 0x00, // code section/function body
        0xfa, 0x23, 0x00, // tglobal.get 0
        0x0b, // end
    ];

    let error = crate::Module::new(&engine, wasm).unwrap_err();
    let error = format!("{error:?}");
    assert!(error.contains("unknown global"), "{error}");
}

transaction_global_test! {
fn module_compilation_accepts_transaction_global_set_helper_lowering(transaction_test_module) {
    let engine = crate::Engine::default();
    transaction_test_module(
        &engine,
        "(module (tglobal (mut i32) (i32.const 0)) (tfunc (tglobal.set 0 (i32.const 42))))",
    );
}
}

#[test]
fn module_compilation_accepts_transaction_memory_size_helper_lowering() {
    let engine = crate::Engine::default();
    transaction_test_module(
        &engine,
        "(module (tmemory 1) (tfunc (result i32) (tmemory.size)))",
    );
}

#[test]
fn module_compilation_accepts_transaction_memory_grow_helper_lowering() {
    let engine = crate::Engine::default();
    transaction_test_module(
        &engine,
        "(module (tmemory 1) (tfunc (result i32) (tmemory.grow (i32.const 1))))",
    );
}

#[test]
fn module_compilation_accepts_transaction_object_helper_lowering() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    crate::Module::new(
        &engine,
        wat::parse_str(
            r#"
                (module
                  (type $s (tstruct (field (mut i32))))
                  (type $ps (tstruct (field (mut i8))))
                  (type $a (tarray (mut i32)))
                  (type $pa (tarray (mut i8)))
                  (type $ra (tarray (mut (tref $s))))
                  (tdata $d "\00\01\02\03")
                  (telem $e (tref $s)
                    (tstruct.new $s (i32.const 1))
                    (tstruct.new $s (i32.const 2)))
                  (tfunc (export "object-smoke") (result i32)
                    (local $sref (tref $s))
                    (local $psref (tref $ps))
                    (local $aref (tref $a))
                    (local $aref2 (tref $a))
                    (local $paref (tref $pa))
                    (local $raref (tref $ra))
                    (local.set $sref
                      (tstruct.new $s (i32.const 41)))
                    (drop (tstruct.new_default $s))
                    (local.set $psref
                      (tstruct.new $ps (i32.const -1)))
                    (drop (tstruct.get_s $ps 0 (tref.cast_read (local.get $psref))))
                    (drop (tstruct.get_u $ps 0 (tref.cast_read (local.get $psref))))
                    (tstruct.set $s 0 (tref.cast_write (local.get $sref)) (i32.const 42))
                    (local.set $aref
                      (tarray.new $a (i32.const 7) (i32.const 4)))
                    (local.set $aref2
                      (tarray.new_default $a (i32.const 4)))
                    (drop (tarray.new_fixed $a 2 (i32.const 1) (i32.const 2)))
                    (local.set $paref
                      (tarray.new_data $pa $d (i32.const 0) (i32.const 4)))
                    (local.set $raref
                      (tarray.new_elem $ra $e (i32.const 0) (i32.const 2)))
                    (tarray.set $a
                      (tref.cast_write (local.get $aref))
                      (i32.const 1)
                      (ti31.get_s (tref.ti31 (i32.const 13))))
                    (drop (tarray.len (local.get $aref)))
                    (drop (tarray.get_s $pa (tref.cast_read (local.get $paref)) (i32.const 0)))
                    (drop (tarray.get_u $pa (tref.cast_read (local.get $paref)) (i32.const 0)))
                    (tarray.fill $a
                      (tref.cast_write (local.get $aref))
                      (i32.const 2)
                      (i32.const 5)
                      (i32.const 1))
                    (tarray.copy $a $a
                      (tref.cast_write (local.get $aref))
                      (i32.const 3)
                      (tref.cast_read (local.get $aref2))
                      (i32.const 0)
                      (i32.const 1))
                    (tarray.init_data $pa $d
                      (tref.cast_write (local.get $paref))
                      (i32.const 1)
                      (i32.const 0)
                      (i32.const 1))
                    (tarray.init_elem $ra $e
                      (tref.cast_write (local.get $raref))
                      (i32.const 0)
                      (i32.const 0)
                      (i32.const 1))
                    (drop (ti31.get_u (tref.ti31 (i32.const 13))))
                    (drop (tany.convert_textern
                      (textern.convert_tany (tref.ti31 (i32.const 7)))))
                    (i32.add
                      (tstruct.get $s 0 (tref.cast_read (local.get $sref)))
                      (tarray.get $a (tref.cast_read (local.get $aref)) (i32.const 1)))))
                "#,
        )
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn transaction_i31_reference_fields_round_trip_as_scalars() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field (mut (tref null ti31)))))
              (tfunc (export "x") (result i32)
                (local $s (tref $s))
                (local.set $s (tstruct.new $s (tref.ti31 (i32.const 13))))
                (ti31.get_s (tstruct.get $s 0 (tref.cast_read (local.get $s))))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let x = instance.get_typed_func::<(), i32>(&mut store, "x").unwrap();

    assert_eq!(x.call(&mut store, ()).unwrap(), 13);
}

#[test]
fn transaction_object_tstruct_does_not_persist_without_publication() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field (mut i32))))
              (tfunc (export "create_set_get") (result i32)
                (local $sref (tref $s))
                (local.set $sref
                  (tstruct.new $s (i32.const 41)))
                (tstruct.set $s 0 (tref.cast_write (local.get $sref)) (i32.const 42))
                (tstruct.get $s 0 (tref.cast_read (local.get $sref))))
              (tfunc (export "i31s") (result i32)
                (ti31.get_s (tref.ti31 (i32.const 0x7fffffff))))
              (tfunc (export "i31u") (result i32)
                (ti31.get_u (tref.ti31 (i32.const 0x7fffffff)))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let create_set_get = instance
        .get_typed_func::<(), i32>(&mut store, "create_set_get")
        .unwrap();
    let i31s = instance
        .get_typed_func::<(), i32>(&mut store, "i31s")
        .unwrap();
    let i31u = instance
        .get_typed_func::<(), i32>(&mut store, "i31u")
        .unwrap();

    assert_eq!(create_set_get.call(&mut store, ()).unwrap(), 42);
    assert_eq!(i31s.call(&mut store, ()).unwrap(), -1);
    assert_eq!(i31u.call(&mut store, ()).unwrap(), 0x7fffffff);
    assert_eq!(store.transaction_object_table().live_count(), 0);
}

#[test]
fn transaction_object_tstruct_get_ref_roundtrips_into_object_operation() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $node (tstruct
                (field (mut i32))
                (field (mut (tref null $node)))))
              (tfunc (export "read_child") (result i32)
                (local $child (tref $node))
                (local $parent (tref $node))
                (local $copy (tref $node))
                (local $roundtrip (tref null $node))
                (local.set $child
                  (tstruct.new $node (i32.const 7) (tref.null $node)))
                (local.set $parent
                  (tstruct.new $node (i32.const 0) (local.get $child)))
                (local.set $copy
                  (tstruct.new $node (i32.const 0) (tref.null $node)))
                (local.set $roundtrip
                  (tstruct.get $node 1 (tref.cast_read (local.get $parent))))
                (tstruct.set $node 1
                  (tref.cast_write (local.get $copy))
                  (local.get $roundtrip))
                (local.set $roundtrip
                  (tstruct.get $node 1 (tref.cast_read (local.get $copy))))
                (tstruct.get $node 0 (tref.cast_read (local.get $roundtrip)))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let read_child = instance
        .get_typed_func::<(), i32>(&mut store, "read_child")
        .unwrap();

    assert_eq!(read_child.call(&mut store, ()).unwrap(), 7);
    assert_eq!(store.transaction_object_table().live_count(), 0);
}

#[test]
fn transaction_boundary_tarray_result_feeds_next_native_operation_without_gc() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $array (tarray i32))
              (tfunc (export "make") (result (tref $array))
                (tarray.new_default $array (i32.const 3)))
              (tfunc (export "len") (param (tref $array)) (result i32)
                (tarray.len (local.get 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let make = instance.get_func(&mut store, "make").unwrap();
    let len = instance.get_func(&mut store, "len").unwrap();

    let mut reference = [crate::Val::I32(0)];
    make.call(&mut store, &[], &mut reference).unwrap();
    let mut result = [crate::Val::I32(0)];
    len.call(&mut store, &reference, &mut result).unwrap();

    assert_eq!(result[0].unwrap_i32(), 3);
    assert_eq!(store.gc_heap_capacity(), 0);
}

#[test]
fn typed_transaction_any_reference_roundtrips_through_wasm_and_host() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $array (tarray i32))
              (tfunc $bounce (import "host" "bounce")
                (param (tref tany)) (result (tref tany)))
              (tfunc (export "make") (result (tref $array))
                (tarray.new_default $array (i32.const 6)))
              (tfunc (export "len") (param (tref $array)) (result i32)
                (tarray.len (local.get 0)))
              (tfunc (export "bounce") (param (tref tany)) (result (tref tany))
                (tcall $bounce (local.get 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let bounce = crate::Func::wrap(
        &mut store,
        |reference: crate::TransactionAnyRef| -> crate::TransactionAnyRef { reference },
    );
    let instance = crate::Instance::new(&mut store, &module, &[bounce.into()]).unwrap();
    let make = instance
        .get_typed_func::<(), crate::TransactionAnyRef>(&mut store, "make")
        .unwrap();
    let len = instance
        .get_typed_func::<crate::TransactionAnyRef, i32>(&mut store, "len")
        .unwrap();
    let bounce = instance
        .get_typed_func::<crate::TransactionAnyRef, crate::TransactionAnyRef>(&mut store, "bounce")
        .unwrap();
    assert!(
        instance
            .get_func(&mut store, "make")
            .unwrap()
            .typed::<(), crate::Rooted<crate::AnyRef>>(&store)
            .is_err()
    );

    let reference = make.call(&mut store, ()).unwrap();
    let reference = bounce.call(&mut store, reference).unwrap();
    assert_eq!(len.call(&mut store, reference).unwrap(), 6);
}

#[test]
fn typed_transaction_extern_and_func_references_use_transaction_domains() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $sig (tfunc))
              (tfunc $target (type $sig))
              (telem declare tfunc $target)
              (tfunc (export "extern")
                (param (tref textern)) (result (tref textern))
                (local.get 0))
              (tfunc (export "make-func") (result (tref $sig))
                (tref.tfunc $target))
              (tfunc (export "func-is-null") (param (tref $sig)) (result i32)
                (tref.is_null (local.get 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let echo = instance
        .get_typed_func::<crate::TransactionExternRef, crate::TransactionExternRef>(
            &mut store, "extern",
        )
        .unwrap();
    assert!(
        instance
            .get_func(&mut store, "extern")
            .unwrap()
            .typed::<crate::Rooted<crate::ExternRef>, crate::Rooted<crate::ExternRef>>(&store)
            .is_err()
    );
    let external = crate::ExternRef::new(&mut store, 613_u32).unwrap();
    let returned = echo
        .call(&mut store, crate::TransactionExternRef::new(external))
        .unwrap();
    assert_eq!(
        *returned
            .get()
            .data(&store)
            .unwrap()
            .unwrap()
            .downcast_ref::<u32>()
            .unwrap(),
        613
    );

    let make_func = instance
        .get_typed_func::<(), crate::TransactionFuncRef>(&mut store, "make-func")
        .unwrap();
    let is_null = instance
        .get_typed_func::<crate::TransactionFuncRef, i32>(&mut store, "func-is-null")
        .unwrap();
    let function = make_func.call(&mut store, ()).unwrap();
    assert_eq!(is_null.call(&mut store, function).unwrap(), 0);
}

#[test]
fn plain_transaction_extern_ref_publication_requires_durable_identity() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (ttable $table 1 texterntref)
              (tfunc (export "set") (param texterntref)
                (ttable.set $table (i32.const 0) (local.get 0)))
              (tfunc (export "get") (result texterntref)
                (ttable.get $table (i32.const 0))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let set = instance
        .get_typed_func::<crate::TransactionExternRef, ()>(&mut store, "set")
        .unwrap();
    let external = crate::ExternRef::new(&mut store, 613_u32).unwrap();

    let error = set
        .call(&mut store, crate::TransactionExternRef::new(external))
        .unwrap_err();
    let error = format!("{error:?}");
    assert!(
        error.contains("without embedded durable external identity"),
        "{error:?}",
    );
}

#[test]
fn durable_transaction_extern_ref_publishes_through_ttable() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (ttable $table 1 texterntref)
              (tfunc (export "set") (param texterntref)
                (ttable.set $table (i32.const 0) (local.get 0)))
              (tfunc (export "get") (result texterntref)
                (ttable.get $table (i32.const 0))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let set = instance
        .get_typed_func::<crate::TransactionExternRef, ()>(&mut store, "set")
        .unwrap();
    let get = instance
        .get_typed_func::<(), Option<crate::TransactionExternRef>>(&mut store, "get")
        .unwrap();
    let external = crate::ExternRef::new(&mut store, 613_u32).unwrap();
    let external =
        crate::TransactionExternRef::new_durable(&mut store, external, 0x5741_5354, 613).unwrap();

    set.call(&mut store, external).unwrap();
    let returned = get.call(&mut store, ()).unwrap().unwrap();
    assert_eq!(
        *returned
            .get()
            .data(&store)
            .unwrap()
            .unwrap()
            .downcast_ref::<u32>()
            .unwrap(),
        613,
    );
}

#[test]
fn durable_transaction_extern_ref_rebinds_same_identity_after_store_restart() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let identity = DurableExternIdentity {
        namespace: 0x5741_5354,
        handle: 91,
        type_layout_id: TypeLayoutId::BUILTIN_EXTERN,
    };

    for host_value in [17_u32, 29_u32] {
        let mut store = crate::Store::new(&engine, ());
        let external = crate::ExternRef::new(&mut store, host_value).unwrap();
        let raw = external.to_raw(&mut store).unwrap();
        let durable = crate::TransactionExternRef::new_durable(
            &mut store,
            external,
            identity.namespace,
            identity.handle,
        )
        .unwrap();

        assert_eq!(
            store.transaction_resolve_durable_extern_ref_for_test(identity),
            Some(raw),
        );
        assert_eq!(
            *durable
                .get()
                .data(&store)
                .unwrap()
                .unwrap()
                .downcast_ref::<u32>()
                .unwrap(),
            host_value,
        );
    }
}

#[test]
fn transaction_tany_table_publishes_transaction_struct_handle() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field i32)))
              (ttable $table 1 tanyref)
              (tfunc (export "run")
                (ttable.set $table
                  (i32.const 0)
                  (tstruct.new $s (i32.const 37))))
              (tfunc (export "get") (result i32)
                (tstruct.get $s 0
                  (tref.cast_read
                    (tref.cast (tref $s)
                      (ttable.get $table (i32.const 0)))))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let run = instance
        .get_typed_func::<(), ()>(&mut store, "run")
        .unwrap();

    run.call(&mut store, ()).unwrap();
    let get = instance
        .get_typed_func::<(), i32>(&mut store, "get")
        .unwrap();
    assert_eq!(get.call(&mut store, ()).unwrap(), 37);
}

#[test]
fn transaction_tany_table_publishes_externalized_durable_extern() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (ttable $table 1 tanyref)
              (tfunc (export "set") (param texterntref)
                (ttable.set $table
                  (i32.const 0)
                  (tany.convert_textern (local.get 0))))
              (tfunc (export "get") (result tanyref)
                (ttable.get $table (i32.const 0))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let set = instance
        .get_typed_func::<crate::TransactionExternRef, ()>(&mut store, "set")
        .unwrap();
    let get = instance.get_func(&mut store, "get").unwrap();
    let external = crate::ExternRef::new(&mut store, 41_u32).unwrap();
    let external =
        crate::TransactionExternRef::new_durable(&mut store, external, 0x5741_5354, 41).unwrap();

    set.call(&mut store, external).unwrap();
    let mut results = [crate::Val::I32(0)];
    get.call(&mut store, &[], &mut results).unwrap();
    let returned = match &results[0] {
        crate::Val::TransactionExternRef(Some(reference)) => reference,
        other => panic!("expected durable external value, got {other:?}"),
    };
    assert_eq!(
        *returned
            .data(&store)
            .unwrap()
            .unwrap()
            .downcast_ref::<u32>()
            .unwrap(),
        41,
    );
}

#[test]
fn transaction_tany_table_preserves_i31_after_publication() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (ttable $table 10 tanyref)
              (tfunc (export "set")
                (ttable.set $table
                  (i32.const 0)
                  (tref.null tany))
                (ttable.set $table
                  (i32.const 1)
                  (tref.null tstruct))
                (ttable.set $table
                  (i32.const 2)
                  (tref.null tnone))
                (ttable.set $table
                  (i32.const 3)
                  (tref.ti31 (i32.const 7))))
              (tfunc (export "null-tests") (result i32)
                (i32.add
                  (tref.is_null (ttable.get $table (i32.const 3)))
                  (tref.test tnullref (ttable.get $table (i32.const 3))))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let set = instance
        .get_typed_func::<(), ()>(&mut store, "set")
        .unwrap();
    let null_tests = instance
        .get_typed_func::<(), i32>(&mut store, "null-tests")
        .unwrap();

    set.call(&mut store, ()).unwrap();
    assert_eq!(null_tests.call(&mut store, ()).unwrap(), 0);
}

#[test]
fn transaction_function_concrete_test_uses_native_function_identity() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $expected (tfunc))
              (type $other (tfunc (param i32)))
              (tfunc $target (type $expected))
              (tfunc $other-target (type $other) (param i32))
              (telem declare tfunc $target $other-target)
              (tfunc (export "matching") (result i32)
                (tref.test (tref $expected) (tref.tfunc $target)))
              (tfunc (export "wrong") (result i32)
                (tref.test (tref $expected) (tref.tfunc $other-target))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "matching")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        1
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "wrong")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        0
    );
}

#[test]
fn transaction_native_external_wrapper_roundtrips_object_and_i31() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field i32)))
              (tfunc $collect (import "host" "collect"))
              (tfunc (export "object") (result i32)
                (local $external texterntref)
                (local.set $external
                  (textern.convert_tany
                    (tstruct.new $s (i32.const 619))))
                (tcall $collect)
                (tstruct.get $s 0
                  (tref.cast_read
                    (tref.cast (tref $s)
                      (tany.convert_textern
                        (local.get $external))))))
              (tfunc (export "i31") (result i32)
                (local $external texterntref)
                (local.set $external
                  (textern.convert_tany
                    (tref.ti31 (i32.const 41))))
                (tcall $collect)
                (ti31.get_s
                  (tref.cast (tref ti31)
                    (tany.convert_textern
                      (local.get $external)))))
              (tfunc (export "operand-stack") (result i32)
                (textern.convert_tany
                  (tstruct.new $s (i32.const 623)))
                (tcall $collect)
                (tstruct.get $s 0
                  (tref.cast_read
                    (tref.cast (tref $s)
                      (tany.convert_textern))))))
            "#,
    );
    let import_ty = match module.imports().next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let collect = crate::Func::new(&mut store, import_ty, |mut caller, _params, _results| {
        let ordinary = crate::ExternRef::new(&mut caller, 620_u32)?;
        caller.gc(None)?;
        assert_eq!(
            *ordinary
                .data(&caller)?
                .unwrap()
                .downcast_ref::<u32>()
                .unwrap(),
            620
        );
        Ok(())
    });
    let instance = crate::Instance::new(&mut store, &module, &[collect.into()]).unwrap();
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "object")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        619
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "i31")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        41
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "operand-stack")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        623
    );
}

// Offset references are opaque to native WasmGC. Their Store bridges are
// reclaimed by our collector after a complete stopped-root inventory, rather
// than by leaving one host-call scope.
fn assert_quiescent_transaction_extern_bridges_reclaimed(store: &mut crate::Store<()>) {
    #[cfg(feature = "transaction-address-offset")]
    {
        let report = store.transaction_gc().unwrap();
        assert!(!report.deferred);
    }
    assert_eq!(store.transaction_extern_root_count_for_test(), 0);
}

#[test]
fn transaction_external_handle_dedup_survives_repeated_copying_gc() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    config.collector(crate::Collector::Auto);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tfunc $make (import "host" "make") (result tanyref))
              (tfunc $bounce (import "host" "bounce")
                (param tanyref) (result tanyref))
              (tfunc $check (import "host" "check"))
              (tfunc (export "run") (result tanyref)
                (local $external tanyref)
                (local.set $external (tcall $make))
                (local.set $external (tcall $bounce (local.get $external)))
                (local.set $external (tcall $bounce (local.get $external)))
                (local.set $external (tcall $bounce (local.get $external)))
                (tcall $check)
                (local.get $external)))
            "#,
    );
    let mut imports = module.imports();
    let make_ty = match imports.next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let bounce_ty = match imports.next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let check_ty = match imports.next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let make = crate::Func::new(&mut store, make_ty, |mut caller, _params, results| {
        results[0] =
            crate::Val::TransactionExternRef(Some(crate::ExternRef::new(&mut caller, 701_u32)?));
        Ok(())
    });
    let bounce = crate::Func::new(&mut store, bounce_ty, |mut caller, params, results| {
        for round in 0..3_u32 {
            {
                let mut scope = crate::RootScope::new(&mut caller);
                for pressure in 0..64_u32 {
                    let _ = crate::ExternRef::new(&mut scope, (round, pressure))?;
                }
            }
            caller.gc(None)?;
        }
        let crate::Val::TransactionExternRef(Some(reference)) = params[0] else {
            panic!(
                "expected transactional external reference, got {:?}",
                params[0]
            );
        };
        assert_eq!(
            *reference
                .data(&caller)?
                .unwrap()
                .downcast_ref::<u32>()
                .unwrap(),
            701
        );
        results[0] = params[0];
        Ok(())
    });
    let check = crate::Func::new(&mut store, check_ty, |caller, _params, _results| {
        assert_eq!(caller.store.0.transaction_extern_root_count_for_test(), 1);
        Ok(())
    });
    let instance = crate::Instance::new(
        &mut store,
        &module,
        &[make.into(), bounce.into(), check.into()],
    )
    .unwrap();
    let run = instance.get_func(&mut store, "run").unwrap();
    let mut result = [crate::Val::I32(0)];
    run.call(&mut store, &[], &mut result).unwrap();
    let crate::Val::TransactionExternRef(Some(reference)) = result[0] else {
        panic!(
            "expected transactional external reference, got {:?}",
            result[0]
        );
    };
    assert_eq!(
        *reference
            .data(&store)
            .unwrap()
            .unwrap()
            .downcast_ref::<u32>()
            .unwrap(),
        701
    );
    assert_quiescent_transaction_extern_bridges_reclaimed(&mut store);
}

#[test]
fn transaction_external_scope_is_unwind_safe_for_dynamic_and_typed_calls() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tfunc $make (import "host" "make") (result tanyref))
              (tfunc $panic (import "host" "panic") (param tanyref))
              (tfunc (export "run")
                (tcall $panic (tcall $make)))
              (tfunc (export "ok") (result i32) (i32.const 709)))
            "#,
    );
    let mut imports = module.imports();
    let make_ty = match imports.next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let panic_ty = match imports.next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let make = crate::Func::new(&mut store, make_ty, |mut caller, _params, results| {
        results[0] =
            crate::Val::TransactionExternRef(Some(crate::ExternRef::new(&mut caller, 707_u32)?));
        Ok(())
    });
    let panic = crate::Func::new(&mut store, panic_ty, |_caller, _params, _results| {
        panic!("intentional transaction host panic")
    });
    let instance = crate::Instance::new(&mut store, &module, &[make.into(), panic.into()]).unwrap();
    let run = instance.get_func(&mut store, "run").unwrap();
    let lifo_before = store.as_context_mut().0.gc_roots().enter_lifo_scope();
    let dynamic_panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run.call(&mut store, &[], &mut []).unwrap()
    }));
    assert!(dynamic_panic.is_err());
    assert!(store.transaction_state().active_transaction().is_none());
    assert!(store.transaction_state().can_collect_volatile_objects());
    assert_eq!(current_thread_transaction(), None);
    assert_quiescent_transaction_extern_bridges_reclaimed(&mut store);
    assert_eq!(
        store.as_context_mut().0.gc_roots().enter_lifo_scope(),
        lifo_before
    );

    let run = run.typed::<(), ()>(&store).unwrap();
    let typed_panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run.call(&mut store, ()).unwrap()
    }));
    assert!(typed_panic.is_err());
    assert!(store.transaction_state().active_transaction().is_none());
    assert!(store.transaction_state().can_collect_volatile_objects());
    assert_eq!(current_thread_transaction(), None);
    assert_quiescent_transaction_extern_bridges_reclaimed(&mut store);
    assert_eq!(
        store.as_context_mut().0.gc_roots().enter_lifo_scope(),
        lifo_before
    );

    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "ok")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        709
    );
    assert_quiescent_transaction_extern_bridges_reclaimed(&mut store);
}

#[test]
fn transaction_external_conversion_result_is_an_operand_stack_root() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    config.collector(crate::Collector::Auto);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field i32)))
              (tfunc $collect (import "host" "collect"))
              (tfunc (export "conversion") (result i32)
                (textern.convert_tany (tstruct.new $s (i32.const 719)))
                (tcall $collect)
                (tstruct.get $s 0
                  (tref.cast_read
                    (tref.cast (tref $s) (tany.convert_textern))))))
            "#,
    );
    let collect_ty = match module.imports().next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let collect = crate::Func::new(&mut store, collect_ty, |mut caller, _params, _results| {
        for pressure in 0..64_u32 {
            let _ = crate::ExternRef::new(&mut caller, pressure)?;
        }
        caller.gc(None)?;
        Ok(())
    });
    let instance = crate::Instance::new(&mut store, &module, &[collect.into()]).unwrap();
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "conversion")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        719
    );
}

transaction_global_test! {
fn transaction_external_global_get_is_an_operand_stack_root(transaction_test_module) {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    config.collector(crate::Collector::Auto);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field i32)))
              (tfunc $collect (import "host" "collect"))
              (tglobal $external (mut texterntref) (tref.null textern))
              (tfunc (export "initialize")
                (tglobal.set $external
                  (textern.convert_tany (tstruct.new $s (i32.const 727)))))
              (tfunc (export "run") (result i32)
                (tglobal.get $external)
                (tglobal.set $external (tref.null textern))
                (tcall $collect)
                (tstruct.get $s 0
                  (tref.cast_read
                    (tref.cast (tref $s) (tany.convert_textern))))))
            "#,
    );
    let collect_ty = match module.imports().next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let collect = crate::Func::new(&mut store, collect_ty, |mut caller, _params, _results| {
        for pressure in 0..64_u32 {
            let _ = crate::ExternRef::new(&mut caller, pressure)?;
        }
        caller.gc(None)?;
        Ok(())
    });
    let instance = crate::Instance::new(&mut store, &module, &[collect.into()]).unwrap();
    instance
        .get_typed_func::<(), ()>(&mut store, "initialize")
        .unwrap()
        .call(&mut store, ())
        .unwrap();
    assert_eq!(store.transaction_extern_root_count_for_test(), usize::from(matches!(
        <super::SelectedAddressing as super::Addressing>::KIND,
        super::TransactionAddressingMode::PersistentOffset
    )));
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "run")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        727
    );
    assert_quiescent_transaction_extern_bridges_reclaimed(&mut store);
}
}

transaction_global_test! {
fn transaction_external_global_write_uses_gc_barriers(transaction_test_module) {
    for collector in [
        crate::Collector::Auto,
        crate::Collector::DeferredReferenceCounting,
    ] {
        let mut config = crate::Config::new();
        config.wasm_gc(true);
        config.collector(collector);
        let engine = crate::Engine::new(&config).unwrap();
        let module = transaction_test_module(
            &engine,
            r#"
                (module
                  (type $s (tstruct (field i32)))
                  (tglobal $external (mut texterntref) (tref.null textern))
                  (tfunc (export "assign") (param i32)
                    (tglobal.set $external
                      (textern.convert_tany
                        (tstruct.new $s (local.get 0)))))
                  (tfunc (export "read") (result i32)
                    (tstruct.get $s 0
                      (tref.cast_read
                        (tref.cast (tref $s)
                          (tany.convert_textern
                            (tglobal.get $external))))))
                  (tfunc (export "clear")
                    (tglobal.set $external (tref.null textern))))
                "#,
        );
        let mut store = crate::Store::new(&engine, ());
        let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
        {
            let mut scope = crate::RootScope::new(&mut store);
            let assign = instance
                .get_typed_func::<i32, ()>(&mut scope, "assign")
                .unwrap();
            for value in [733, 739, 743] {
                assign.call(&mut scope, value).unwrap();
                scope.as_context_mut().gc(None).unwrap();
            }
        }
        store.gc(None).unwrap();
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "read")
                .unwrap()
                .call(&mut store, ())
                .unwrap(),
            743,
            "collector {collector:?} retained a stale transactional external global"
        );
        #[cfg(feature = "transaction-address-offset")]
        {
            let report = store.transaction_gc().unwrap();
            assert!(!report.deferred);
        }
        // The wrapper owns the transactional object root independently of the
        // temporary host bridge. Check the global again after bridge pruning.
        assert_eq!(store.transaction_extern_root_count_for_test(), 0);
        assert_eq!(instance.get_typed_func::<(), i32>(&mut store, "read").unwrap().call(&mut store, ()).unwrap(), 743);
        instance.get_typed_func::<(), ()>(&mut store, "clear").unwrap().call(&mut store, ()).unwrap();
        assert_quiescent_transaction_extern_bridges_reclaimed(&mut store);
    }
}
}

#[test]
fn transaction_externalized_results_decode_dynamically_and_typed() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field i32)))
              (tfunc (export "make-object") (result (tref textern))
                (textern.convert_tany (tstruct.new $s (i32.const 631))))
              (tfunc (export "read-object") (param (tref textern)) (result i32)
                (tstruct.get $s 0
                  (tref.cast_read
                    (tref.cast (tref $s)
                      (tany.convert_textern (local.get 0))))))
              (tfunc (export "make-i31") (result (tref textern))
                (textern.convert_tany (tref.ti31 (i32.const 43))))
              (tfunc (export "read-i31") (param (tref textern)) (result i32)
                (ti31.get_s
                  (tref.cast (tref ti31)
                    (tany.convert_textern (local.get 0))))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();

    let mut externalized = [crate::Val::I32(0)];
    instance
        .get_func(&mut store, "make-object")
        .unwrap()
        .call(&mut store, &[], &mut externalized)
        .unwrap();
    let mut value = [crate::Val::I32(0)];
    instance
        .get_func(&mut store, "read-object")
        .unwrap()
        .call(&mut store, &externalized, &mut value)
        .unwrap();
    assert_eq!(value[0].unwrap_i32(), 631);

    let make_i31 = instance
        .get_typed_func::<(), crate::TransactionExternRef>(&mut store, "make-i31")
        .unwrap();
    let read_i31 = instance
        .get_typed_func::<crate::TransactionExternRef, i32>(&mut store, "read-i31")
        .unwrap();
    let externalized = make_i31.call(&mut store, ()).unwrap();
    assert_eq!(read_i31.call(&mut store, externalized).unwrap(), 43);
}

#[test]
fn transaction_exact_external_parameter_and_call_result_are_gc_roots() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field i32)))
              (tfunc $collect (import "host" "collect"))
              (tfunc $use (param texterntref) (result i32)
                (tcall $collect)
                (tstruct.get $s 0
                  (tref.cast_read
                    (tref.cast (tref $s)
                      (tany.convert_textern (local.get 0))))))
              (tfunc $make (result texterntref)
                (textern.convert_tany (tstruct.new $s (i32.const 641))))
              (tfunc (export "parameter") (result i32)
                (tcall $use
                  (textern.convert_tany (tstruct.new $s (i32.const 639)))))
              (tfunc (export "result") (result i32)
                (local $external texterntref)
                (local.set $external (tcall $make))
                (tcall $collect)
                (tstruct.get $s 0
                  (tref.cast_read
                    (tref.cast (tref $s)
                      (tany.convert_textern (local.get $external)))))))
            "#,
    );
    let import_ty = match module.imports().next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let collect = crate::Func::new(&mut store, import_ty, |mut caller, _params, _results| {
        let ordinary = crate::ExternRef::new(&mut caller, 640_u32)?;
        caller.gc(None)?;
        assert_eq!(
            *ordinary
                .data(&caller)?
                .unwrap()
                .downcast_ref::<u32>()
                .unwrap(),
            640
        );
        Ok(())
    });
    let instance = crate::Instance::new(&mut store, &module, &[collect.into()]).unwrap();
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "parameter")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        639
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "result")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        641
    );
}

transaction_global_test! {
fn transaction_externalized_global_snapshot_is_the_only_gc_root(transaction_test_module) {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field i32)))
              (tfunc $collect (import "host" "collect"))
              (tglobal $external (mut texterntref) (tref.null textern))
              (tfunc (export "run") (result i32)
                (tglobal.set $external
                  (textern.convert_tany (tstruct.new $s (i32.const 647))))
                (tcall $collect)
                (tstruct.get $s 0
                  (tref.cast_read
                    (tref.cast (tref $s)
                      (tany.convert_textern (tglobal.get $external)))))))
            "#,
    );
    let import_ty = match module.imports().next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let collect = crate::Func::new(&mut store, import_ty, |mut caller, _params, _results| {
        caller.gc(None)?;
        Ok(())
    });
    let instance = crate::Instance::new(&mut store, &module, &[collect.into()]).unwrap();
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "run")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        647
    );
}
}

#[test]
fn transaction_failed_object_to_i31_cast_does_not_coerce_numeric_field() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field i32)))
              (type $cast-result (func (result (tref ti31))))
              (tfunc (export "object") (result i32)
                (local $any tanyref)
                (local.set $any (tstruct.new $s (i32.const 29)))
                (block $cast (type $cast-result)
                  (br_on_tcast $cast tanyref (tref ti31)
                    (local.get $any))
                  (return (i32.const -1)))
                (ti31.get_s))
              (tfunc (export "i31") (result i32)
                (local $any tanyref)
                (local.set $any (tref.ti31 (i32.const 29)))
                (block $cast (type $cast-result)
                  (br_on_tcast $cast tanyref (tref ti31)
                    (local.get $any))
                  (return (i32.const -1)))
                (ti31.get_s)))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "object")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        -1
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "i31")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        29
    );
}

#[test]
fn transaction_boundary_tstruct_result_feeds_next_native_operation_without_gc() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $struct (tstruct (field i32)))
              (tfunc (export "make") (result (tref $struct))
                (tstruct.new $struct (i32.const 37)))
              (tfunc (export "get") (param (tref $struct)) (result i32)
                (tstruct.get $struct 0 (tref.cast_read (local.get 0)))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let make = instance.get_func(&mut store, "make").unwrap();
    let get = instance.get_func(&mut store, "get").unwrap();

    let mut reference = [crate::Val::I32(0)];
    make.call(&mut store, &[], &mut reference).unwrap();
    let mut result = [crate::Val::I32(0)];
    get.call(&mut store, &reference, &mut result).unwrap();

    assert_eq!(result[0].unwrap_i32(), 37);
    assert_eq!(store.gc_heap_capacity(), 0);
}

#[test]
fn transaction_boundary_conflict_style_host_bounce_preserves_object_without_gc() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $struct (tstruct (field i32)))
              (tfunc $bounce (import "host" "bounce")
                (param (tref $struct)) (result (tref $struct)))
              (tfunc (export "run") (result i32)
                (tstruct.get $struct 0
                  (tref.cast_read
                    (tcall $bounce (tstruct.new $struct (i32.const 91)))))))
            "#,
    );
    let import_ty = match module.imports().next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let bounce = crate::Func::new(&mut store, import_ty, |_caller, params, results| {
        results[0] = params[0];
        Ok(())
    });
    let instance = crate::Instance::new(&mut store, &module, &[bounce.into()]).unwrap();
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .unwrap();

    assert_eq!(run.call(&mut store, ()).unwrap(), 91);
    assert_eq!(store.gc_heap_capacity(), 0);
}

#[test]
fn transaction_reference_local_is_not_an_ordinary_gc_stack_root() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $array (tarray i32))
              (tfunc $collect (import "host" "collect"))
              (tfunc (export "run") (result i32)
                (local $array (tref null $array))
                (local.set $array
                  (select (result (tref null $array))
                    (tarray.new_default $array (i32.const 2))
                    (tref.null $array)
                    (i32.const 1)))
                (tcall $collect)
                (tarray.len (local.get $array))))
            "#,
    );
    let import_ty = match module.imports().next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let collect = crate::Func::new(&mut store, import_ty, |mut caller, _params, _results| {
        let ordinary = crate::ExternRef::new(&mut caller, 101_u32)?;
        caller.gc(None)?;
        assert_eq!(
            *ordinary
                .data(&caller)?
                .unwrap()
                .downcast_ref::<u32>()
                .unwrap(),
            101
        );
        Ok(())
    });
    let instance = crate::Instance::new(&mut store, &module, &[collect.into()]).unwrap();
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .unwrap();

    assert_eq!(run.call(&mut store, ()).unwrap(), 2);
}

transaction_global_test! {
fn transaction_reference_global_is_not_an_ordinary_gc_root(transaction_test_module) {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $array (tarray i32))
              (tfunc $collect (import "host" "collect"))
              (tglobal $array (mut (tref null $array)) (tref.null $array))
              (tfunc (export "run") (result i32)
                (tglobal.set $array (tarray.new_default $array (i32.const 4)))
                (tcall $collect)
                (tarray.len (tglobal.get $array))))
            "#,
    );
    let import_ty = match module.imports().next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let collect = crate::Func::new(&mut store, import_ty, |mut caller, _params, _results| {
        let ordinary = crate::ExternRef::new(&mut caller, 102_u32)?;
        caller.gc(None)?;
        assert_eq!(
            *ordinary
                .data(&caller)?
                .unwrap()
                .downcast_ref::<u32>()
                .unwrap(),
            102
        );
        Ok(())
    });
    let instance = crate::Instance::new(&mut store, &module, &[collect.into()]).unwrap();
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .unwrap();

    assert_eq!(run.call(&mut store, ()).unwrap(), 4);
}
}

#[test]
fn transaction_boundary_textern_null_roundtrips_without_gc() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tfunc (export "make") (result texterntref)
                (tref.null textern))
              (tfunc (export "is-null") (param texterntref) (result i32)
                (tref.is_null (local.get 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let make = instance.get_func(&mut store, "make").unwrap();
    let is_null = instance.get_func(&mut store, "is-null").unwrap();

    let mut reference = [crate::Val::I32(0)];
    make.call(&mut store, &[], &mut reference).unwrap();
    let mut result = [crate::Val::I32(0)];
    is_null.call(&mut store, &reference, &mut result).unwrap();

    assert_eq!(result[0].unwrap_i32(), 1);
    assert_eq!(store.gc_heap_capacity(), 0);
}

#[test]
fn transaction_boundary_textern_host_identity_roundtrips_through_native_calls() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tfunc $bounce (import "host" "bounce")
                (param texterntref) (result texterntref))
              (tfunc (export "roundtrip") (param texterntref) (result texterntref)
                (tcall $bounce (local.get 0)))
              (tfunc (export "is-null") (param texterntref) (result i32)
                (tref.is_null (local.get 0))))
            "#,
    );
    let import_ty = match module.imports().next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let reference = crate::ExternRef::new(&mut store, 73_u32).unwrap();
    let raw = crate::ValRaw::externref(reference.to_raw(&mut store).unwrap());
    let value = unsafe { crate::Val::from_raw(&mut store, raw, import_ty.param(0).unwrap()) };
    let bounce = crate::Func::new(&mut store, import_ty, |_caller, params, results| {
        results[0] = params[0];
        Ok(())
    });
    let instance = crate::Instance::new(&mut store, &module, &[bounce.into()]).unwrap();
    let roundtrip = instance.get_func(&mut store, "roundtrip").unwrap();
    let is_null = instance.get_func(&mut store, "is-null").unwrap();

    let mut returned = [crate::Val::I32(0)];
    roundtrip.call(&mut store, &[value], &mut returned).unwrap();
    assert!(
        crate::_internal::transaction_persistence::transaction_wast_extern_ref_host_matches(
            &store,
            &returned[0],
            73,
        )
    );
    let mut result = [crate::Val::I32(0)];
    is_null.call(&mut store, &returned, &mut result).unwrap();
    assert_eq!(result[0].unwrap_i32(), 0);
}

#[test]
fn transaction_boundary_tfuncref_result_feeds_next_transaction_operation_without_gc() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $sig (tfunc (result i32)))
              (tfunc $target (type $sig) (i32.const 52))
              (telem declare tfunc $target)
              (tfunc (export "make") (result (tref $sig))
                (tref.tfunc $target))
              (tfunc (export "is-null") (param (tref $sig)) (result i32)
                (tref.is_null (local.get 0))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let make = instance.get_func(&mut store, "make").unwrap();
    let is_null = instance.get_func(&mut store, "is-null").unwrap();

    let mut reference = [crate::Val::I32(0)];
    make.call(&mut store, &[], &mut reference).unwrap();
    let mut result = [crate::Val::I32(0)];
    is_null.call(&mut store, &reference, &mut result).unwrap();

    assert_eq!(result[0].unwrap_i32(), 0);
    assert_eq!(store.gc_heap_capacity(), 0);
}

#[test]
fn transaction_boundary_ti31_result_roundtrips_without_gc() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tfunc $make (import "host" "make") (result tanyref))
              (tfunc (export "read") (result (tref ti31))
                (tcall $make)
                (block $cast (param tanyref) (result (tref ti31))
                  (br_on_tcast $cast tanyref (tref ti31))
                  unreachable)))
            "#,
    );
    let import_ty = match module.imports().next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let result_ty = import_ty.result(0).unwrap();
    let raw = crate::ValRaw::transactionref(
        wasmtime_environ::TransactionRefBits::try_from(ObjectTable::encode_raw_i31_ref(29))
            .unwrap(),
    );
    let value = unsafe { crate::Val::from_raw(&mut store, raw, result_ty) };
    let make = crate::Func::new(&mut store, import_ty, move |_caller, _params, results| {
        results[0] = value;
        Ok(())
    });
    let instance = crate::Instance::new(&mut store, &module, &[make.into()]).unwrap();
    let read = instance.get_func(&mut store, "read").unwrap();

    let mut result = [crate::Val::I32(0)];
    read.call(&mut store, &[], &mut result).unwrap();

    let crate::Val::TransactionRef(reference) = result[0] else {
        panic!("expected transactional i31, got {:?}", result[0]);
    };
    assert_eq!(reference.i31_value(), Some(29));
    assert_eq!(store.gc_heap_capacity(), 0);
}

#[test]
fn transaction_boundary_rejects_wrong_object_type_and_nullability() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $array (tarray i32))
              (type $struct (tstruct (field i32)))
              (tfunc (export "make-array") (result (tref $array))
                (tarray.new_default $array (i32.const 1)))
              (tfunc (export "make-null") (result (tref null $struct))
                (tref.null $struct))
              (tfunc (export "take-struct") (param (tref $struct))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let make_array = instance.get_func(&mut store, "make-array").unwrap();
    let make_null = instance.get_func(&mut store, "make-null").unwrap();
    let take_struct = instance.get_func(&mut store, "take-struct").unwrap();

    let mut array = [crate::Val::I32(0)];
    make_array.call(&mut store, &[], &mut array).unwrap();
    let mut null = [crate::Val::I32(0)];
    make_null.call(&mut store, &[], &mut null).unwrap();

    assert!(take_struct.call(&mut store, &array, &mut []).is_err());
    assert!(take_struct.call(&mut store, &null, &mut []).is_err());
    assert_eq!(store.gc_heap_capacity(), 0);
}

#[test]
fn transaction_boundary_rejects_external_identity_as_internal_or_bottom_type() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $array (tarray i32))
              (type $struct (tstruct (field i32)))
              (tfunc (export "take-any") (param tanyref))
              (tfunc (export "take-extern") (param texterntref))
              (tfunc (export "take-non-null-extern") (param (tref textern)))
              (tfunc (export "take-eq") (param teqref))
              (tfunc (export "take-array") (param (tref $array)))
              (tfunc (export "take-struct") (param (tref $struct)))
              (tfunc (export "take-noextern") (param tnullexterntref)))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let reference = crate::ExternRef::new(&mut store, 211_u32).unwrap();
    let value = crate::Val::TransactionExternRef(Some(reference));

    for name in ["take-any", "take-extern", "take-non-null-extern"] {
        instance
            .get_func(&mut store, name)
            .unwrap()
            .call(&mut store, &[value], &mut [])
            .unwrap();
    }
    for name in ["take-eq", "take-array", "take-struct", "take-noextern"] {
        assert!(
            instance
                .get_func(&mut store, name)
                .unwrap()
                .call(&mut store, &[value], &mut [])
                .is_err(),
            "external identity incorrectly matched {name}"
        );
    }

    let null_external = crate::Val::TransactionExternRef(None);
    for name in ["take-extern", "take-noextern"] {
        instance
            .get_func(&mut store, name)
            .unwrap()
            .call(&mut store, &[null_external], &mut [])
            .unwrap();
    }
    for name in [
        "take-any",
        "take-non-null-extern",
        "take-eq",
        "take-array",
        "take-struct",
    ] {
        assert!(
            instance
                .get_func(&mut store, name)
                .unwrap()
                .call(&mut store, &[null_external], &mut [])
                .is_err(),
            "null external identity incorrectly matched {name}"
        );
    }
}

#[test]
fn transaction_escape_retention_failure_releases_prepared_allocations_on_abort() {
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let engine = crate::Engine::default();
    let mut store = crate::Store::new(&engine, ());
    let bad_child = ObjectId { object_index: 999 };
    store.transaction_state_mut().begin().unwrap();
    let (first_result, first_result_handle, parent, parent_handle) = {
        let context = store.as_context_mut();
        let (state, objects) = context.0.transaction_state_and_object_table_mut();
        let first_result = state
            .allocate_transaction_local_struct(vec![ObjectValue::I32(0)], None)
            .unwrap();
        let first_result_handle = state
            .transaction_ref_handle_for_object_id_avoiding(objects, first_result, |_| false)
            .unwrap();
        let parent = state
            .allocate_transaction_local_struct(
                vec![
                    ObjectValue::Ref(Some(first_result)),
                    ObjectValue::Ref(Some(bad_child)),
                ],
                None,
            )
            .unwrap();
        let handle = state
            .transaction_ref_handle_for_object_id_avoiding(objects, parent, |_| false)
            .unwrap();
        (first_result, first_result_handle, parent, handle)
    };

    {
        let context = store.as_context_mut();
        crate::runtime::vm::libcalls::transaction_preserve_tref_result_impl(
            context.0,
            first_result_handle,
        )
        .unwrap();
    }
    assert!(
        store
            .transaction_state()
            .promoted_object_for_test(first_result)
            .is_none()
    );

    {
        let context = store.as_context_mut();
        crate::runtime::vm::libcalls::transaction_preserve_tref_result_impl(
            context.0,
            parent_handle,
        )
        .unwrap();
    }
    assert_eq!(store.transaction_object_table().live_count(), 0);
    let error = {
        let context = store.as_context_mut();
        let (state, objects) = context.0.transaction_state_and_object_table_mut();
        let error = state
            .finalize_transaction_local_objects_after_promotion(objects)
            .unwrap_err();
        assert!(objects.live_count() > 0);
        state.abort_allocated_objects(objects).unwrap();
        error
    };

    assert!(error.to_string().contains("object table slot is not live"));
    assert_eq!(store.transaction_state().active_transaction(), None);
    assert_eq!(current_thread_transaction_for_test(), None);
    assert_eq!(store.transaction_object_table().live_count(), 0);
    assert_eq!(
        store.transaction_state().promoted_object_for_test(parent),
        None
    );
    assert_eq!(
        store
            .transaction_state()
            .promoted_object_for_test(first_result),
        None
    );
    assert_eq!(
        store.transaction_state().allocated_object_count_for_test(),
        0
    );
}

#[test]
fn transaction_external_identity_survives_local_select_block_and_real_gc() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tfunc $make (import "host" "make") (result tanyref))
              (tfunc $collect (import "host" "collect"))
              (tfunc (export "run") (result tanyref)
                (local $external tanyref)
                (select (result tanyref)
                  (tcall $make)
                  (tref.null tany)
                  (i32.const 1))
                (block $pass (param tanyref) (result tanyref)
                  (br $pass))
                (local.set $external)
                (tcall $collect)
                (local.get $external)))
            "#,
    );
    let mut imports = module.imports();
    let make_ty = match imports.next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let collect_ty = match imports.next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let make = crate::Func::new(&mut store, make_ty, |mut caller, _params, results| {
        let reference = crate::ExternRef::new(&mut caller, 307_u32)?;
        results[0] = crate::Val::TransactionExternRef(Some(reference));
        Ok(())
    });
    let collect = crate::Func::new(&mut store, collect_ty, |mut caller, _params, _results| {
        let ordinary = crate::ExternRef::new(&mut caller, 308_u32)?;
        caller.gc(None)?;
        assert_eq!(
            *ordinary
                .data(&caller)?
                .unwrap()
                .downcast_ref::<u32>()
                .unwrap(),
            308
        );
        Ok(())
    });
    let instance =
        crate::Instance::new(&mut store, &module, &[make.into(), collect.into()]).unwrap();
    let run = instance.get_func(&mut store, "run").unwrap();
    let mut result = [crate::Val::I32(0)];
    run.call(&mut store, &[], &mut result).unwrap();
    let crate::Val::TransactionExternRef(Some(reference)) = result[0] else {
        panic!(
            "expected transactional external reference, got {:?}",
            result[0]
        );
    };
    assert_eq!(
        *reference
            .data(&store)
            .unwrap()
            .unwrap()
            .downcast_ref::<u32>()
            .unwrap(),
        307
    );
    assert_quiescent_transaction_extern_bridges_reclaimed(&mut store);
}

#[test]
fn transaction_external_exact_local_is_a_real_gc_root() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tfunc $make (import "host" "make") (result texterntref))
              (tfunc $collect (import "host" "collect"))
              (tfunc (export "run") (result texterntref)
                (local $external texterntref)
                (local.set $external (tcall $make))
                (tcall $collect)
                (local.get $external)))
            "#,
    );
    let mut imports = module.imports();
    let make_ty = match imports.next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let collect_ty = match imports.next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let make = crate::Func::new(&mut store, make_ty, |mut caller, _params, results| {
        let reference = crate::ExternRef::new(&mut caller, 503_u32)?;
        results[0] = crate::Val::TransactionExternRef(Some(reference));
        Ok(())
    });
    let collect = crate::Func::new(&mut store, collect_ty, |mut caller, _params, _results| {
        caller.gc(None)?;
        Ok(())
    });
    let instance =
        crate::Instance::new(&mut store, &module, &[make.into(), collect.into()]).unwrap();
    let run = instance.get_func(&mut store, "run").unwrap();
    let mut result = [crate::Val::I32(0)];
    run.call(&mut store, &[], &mut result).unwrap();
    let crate::Val::TransactionExternRef(Some(reference)) = result[0] else {
        panic!(
            "expected transactional external reference, got {:?}",
            result[0]
        );
    };
    assert_eq!(
        *reference
            .data(&store)
            .unwrap()
            .unwrap()
            .downcast_ref::<u32>()
            .unwrap(),
        503
    );
}

transaction_global_test! {
fn transaction_external_exact_global_is_a_real_gc_root(transaction_test_module) {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tfunc $make (import "host" "make") (result texterntref))
              (tfunc $collect (import "host" "collect"))
              (tglobal $external (mut texterntref) (tref.null textern))
              (tfunc (export "run") (result texterntref)
                (tglobal.set $external (tcall $make))
                (tcall $collect)
                (tglobal.get $external)))
            "#,
    );
    let mut imports = module.imports();
    let make_ty = match imports.next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let collect_ty = match imports.next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let external = crate::_internal::transaction_persistence::new_durable_extern_ref_for_test(
        &mut store, 7, 507, 1,
    )
    .unwrap();
    let make = crate::Func::new(&mut store, make_ty, move |_caller, _params, results| {
        results[0] = crate::Val::TransactionExternRef(Some(external));
        Ok(())
    });
    let collect = crate::Func::new(&mut store, collect_ty, |mut caller, _params, _results| {
        caller.gc(None)?;
        Ok(())
    });
    let instance =
        crate::Instance::new(&mut store, &module, &[make.into(), collect.into()]).unwrap();
    let run = instance.get_func(&mut store, "run").unwrap();
    let mut result = [crate::Val::I32(0)];
    run.call(&mut store, &[], &mut result).unwrap();
    let crate::Val::TransactionExternRef(Some(reference)) = result[0] else {
        panic!(
            "expected transactional external reference, got {:?}",
            result[0]
        );
    };
    let data = reference.data(&store).unwrap().unwrap();
    let data = data
        .downcast_ref::<crate::runtime::transaction::DurableExternRefHostData>()
        .unwrap();
    assert_eq!(data.identity().handle, 507);
}
}

#[test]
fn typed_transaction_any_external_result_is_retained_across_real_gc() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tfunc $make (import "host" "make") (result (tref tany)))
              (tfunc $collect (import "host" "collect"))
              (tfunc (export "run") (result (tref tany))
                (tcall $make)
                (tcall $collect)))
            "#,
    );
    let mut imports = module.imports();
    let collect_ty = match imports.nth(1).unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let make = crate::Func::wrap(
        &mut store,
        |mut caller: crate::Caller<'_, ()>| -> crate::TransactionAnyRef {
            let reference = crate::ExternRef::new(&mut caller, 509_u32).unwrap();
            crate::TransactionAnyRef::from_extern(reference)
        },
    );
    let collect = crate::Func::new(&mut store, collect_ty, |mut caller, _params, _results| {
        caller.gc(None)?;
        Ok(())
    });
    let instance =
        crate::Instance::new(&mut store, &module, &[make.into(), collect.into()]).unwrap();
    let run = instance
        .get_typed_func::<(), crate::TransactionAnyRef>(&mut store, "run")
        .unwrap();
    let reference = run.call(&mut store, ()).unwrap().as_extern().unwrap();
    assert_eq!(
        *reference
            .data(&store)
            .unwrap()
            .unwrap()
            .downcast_ref::<u32>()
            .unwrap(),
        509
    );
    assert_quiescent_transaction_extern_bridges_reclaimed(&mut store);
}

#[test]
fn transaction_external_in_tany_cast_is_native_and_preserves_identity_across_gc() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tfunc $make (import "host" "make") (result tanyref))
              (tfunc $collect (import "host" "collect"))
              (tfunc (export "run") (result tanyref)
                (local $any tanyref)
                (local.set $any (tcall $make))
                (tcall $collect)
                (local.get $any)
                (block $cast (param tanyref) (result (tref ti31))
                  (br_on_tcast $cast tanyref (tref ti31))
                  (drop)
                  (local.get $any)
                  (return))
                (drop)
                (unreachable)))
            "#,
    );
    let mut imports = module.imports();
    let make_ty = match imports.next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let collect_ty = match imports.next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected function import, found {other:?}"),
    };
    let mut store = crate::Store::new(&engine, ());
    let make = crate::Func::new(&mut store, make_ty, |mut caller, _params, results| {
        let reference = crate::ExternRef::new(&mut caller, 401_u32)?;
        results[0] = crate::Val::TransactionExternRef(Some(reference));
        Ok(())
    });
    let collect = crate::Func::new(&mut store, collect_ty, |mut caller, _params, _results| {
        caller.gc(None)?;
        Ok(())
    });
    let instance =
        crate::Instance::new(&mut store, &module, &[make.into(), collect.into()]).unwrap();
    let run = instance.get_func(&mut store, "run").unwrap();
    let mut result = [crate::Val::I32(0)];
    run.call(&mut store, &[], &mut result).unwrap();
    let crate::Val::TransactionExternRef(Some(reference)) = result[0] else {
        panic!(
            "expected transactional external reference, got {:?}",
            result[0]
        );
    };
    assert_eq!(
        *reference
            .data(&store)
            .unwrap()
            .unwrap()
            .downcast_ref::<u32>()
            .unwrap(),
        401
    );
}

#[test]
fn transaction_object_tstruct_tfail_frees_new_object_record() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field (mut i32))))
              (func (export "create_fail")
                (tblock
                  ((drop (tstruct.new $s (i32.const 41)))
                   (tfail (i32.const 0)))
                  (else (drop)))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let create_fail = instance
        .get_typed_func::<(), ()>(&mut store, "create_fail")
        .unwrap();

    create_fail.call(&mut store, ()).unwrap();

    assert_eq!(store.transaction_object_table().live_count(), 0);
}

#[test]
fn transaction_object_tstruct_trap_frees_new_object_record() {
    clear_current_thread_transaction_for_test();
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field (mut i32))))
              (tfunc (export "create_trap")
                (drop (tstruct.new $s (i32.const 41)))
                (unreachable))
              (tfunc (export "create_ok") (result i32)
                (local $s (tref $s))
                (local.set $s (tstruct.new $s (i32.const 7)))
                (tstruct.get $s 0 (tref.cast_read (local.get $s)))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let create_trap = instance
        .get_typed_func::<(), ()>(&mut store, "create_trap")
        .unwrap();
    let create_ok = instance
        .get_typed_func::<(), i32>(&mut store, "create_ok")
        .unwrap();

    assert!(create_trap.call(&mut store, ()).is_err());
    assert_eq!(current_thread_transaction_for_test(), None);
    assert_eq!(store.transaction_object_table().live_count(), 0);

    assert_eq!(create_ok.call(&mut store, ()).unwrap(), 7);
    assert_eq!(current_thread_transaction_for_test(), None);
    assert_eq!(store.transaction_object_table().live_count(), 0);
}

#[test]
fn pglobal_object_staged_writes_roll_back_and_survive_reopen() {
    clear_current_thread_transaction_for_test();
    let mut config = crate::Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field (mut i32))))
              (pglobal $slot (mut (tref null $s)) (tref.null $s))
              (tfunc (export "new") (result i32)
                (local $root (tref $s))
                (local $value i32)
                (local.set $root (tstruct.new $s (i32.const 1)))
                (local.set $value
                  (tstruct.get $s 0 (tref.cast_read (local.get $root))))
                (tglobal.set $slot (local.get $root))
                (local.get $value))
              (tfunc (export "read") (result i32)
                (tstruct.get $s 0
                  (tref.cast_read (tref.as_non_null (tglobal.get $slot)))))
              (func (export "write_fail")
                (tblock
                  ((tstruct.set $s 0
                     (tref.cast_write (tref.as_non_null (tglobal.get $slot)))
                     (i32.const 99))
                   (tfail (i32.const 0)))
                  (else (drop))))
              (tfunc (export "write_trap")
                (tstruct.set $s 0
                  (tref.cast_write (tref.as_non_null (tglobal.get $slot)))
                  (i32.const 77))
                (unreachable))
              (tfunc (export "write_ok") (param i32)
                (tstruct.set $s 0
                  (tref.cast_write (tref.as_non_null (tglobal.get $slot)))
                  (local.get 0))))
            "#,
    );
    let directory = tempfile::tempdir().unwrap();
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let mut store = crate::Store::new(&engine, ());
    store
        .create_transaction_storage(&module, &memory, &log, 64)
        .unwrap();
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let new = instance
        .get_typed_func::<(), i32>(&mut store, "new")
        .unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();
    let write_fail = instance
        .get_typed_func::<(), ()>(&mut store, "write_fail")
        .unwrap();
    let write_trap = instance
        .get_typed_func::<(), ()>(&mut store, "write_trap")
        .unwrap();
    let write_ok = instance
        .get_typed_func::<i32, ()>(&mut store, "write_ok")
        .unwrap();

    assert_eq!(new.call(&mut store, ()).unwrap(), 1);
    let objects = store.transaction_object_table();
    assert_eq!(objects.live_count(), 1);
    let live_ids = objects.live_object_ids_for_test();
    assert_eq!(live_ids.len(), 1);
    assert!(objects.is_persistent(live_ids[0]).unwrap());

    assert_eq!(read.call(&mut store, ()).unwrap(), 1);

    write_fail.call(&mut store, ()).unwrap();
    assert_eq!(current_thread_transaction_for_test(), None);
    assert_eq!(read.call(&mut store, ()).unwrap(), 1);

    write_trap.call(&mut store, ()).unwrap_err();
    assert_eq!(current_thread_transaction_for_test(), None);
    assert_eq!(read.call(&mut store, ()).unwrap(), 1);

    write_ok.call(&mut store, 5).unwrap();
    assert_eq!(current_thread_transaction_for_test(), None);
    assert_eq!(read.call(&mut store, ()).unwrap(), 5);
    let objects = store.transaction_object_table();
    assert_eq!(objects.live_count(), 1);
    let live_ids = objects.live_object_ids_for_test();
    assert_eq!(live_ids.len(), 1);
    assert!(objects.is_persistent(live_ids[0]).unwrap());
    drop(store);
    let mut reopened = crate::Store::new(&engine, ());
    reopened
        .open_transaction_storage(&module, &memory, &log)
        .unwrap();
    let recovered = crate::Instance::new(&mut reopened, &module, &[]).unwrap();
    assert_eq!(
        recovered
            .get_typed_func::<(), i32>(&mut reopened, "read")
            .unwrap()
            .call(&mut reopened, ())
            .unwrap(),
        5
    );
}

#[test]
fn ordinary_global_rejects_transaction_object_publication() {
    clear_current_thread_transaction_for_test();
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let wasm = wat::parse_str(
        r#"
            (module
              (type $s (tstruct (field (mut i32))))
              (global $slot (mut (ref null $s)) (ref.null $s))
              (tfunc (export "create")
                (global.set $slot (tstruct.new $s (i32.const 41))))
              (tfunc (export "read") (result i32)
                (tstruct.get $s 0 (tref.cast_read (global.get $slot)))))
        "#,
    )
    .unwrap();
    let err = crate::Module::new(&engine, wasm).unwrap_err();
    let debug = format!("{err:?}");
    assert!(
        debug.contains("type mismatch")
            && debug.contains("expected (ref null $type), found (tref $type)"),
        "{debug}"
    );
}

#[test]
fn transaction_object_tarray_does_not_persist_without_publication() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray (mut i32)))
              (tfunc (export "create_set_get") (result i32)
                (local $aref (tref $a))
                (local.set $aref
                  (tarray.new $a (i32.const 7) (i32.const 3)))
                (tarray.set $a (tref.cast_write (local.get $aref)) (i32.const 1) (i32.const 42))
                (i32.add
                  (tarray.len (local.get $aref))
                  (tarray.get $a (tref.cast_read (local.get $aref)) (i32.const 1)))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let create_set_get = instance
        .get_typed_func::<(), i32>(&mut store, "create_set_get")
        .unwrap();

    assert_eq!(create_set_get.call(&mut store, ()).unwrap(), 45);
    assert_eq!(store.transaction_object_table().live_count(), 0);
}

#[test]
fn transaction_object_constructors_use_local_handles_without_publishing() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field (mut i32))))
              (type $a (tarray (mut (tref null $s))))
              (tfunc (export "exercise") (result i32)
                (local $sref (tref $s))
                (local $aref (tref $a))
                (local $roundtrip (tref null $s))
                (local.set $sref
                  (tstruct.new $s (i32.const 41)))
                (tstruct.set $s 0 (tref.cast_write (local.get $sref)) (i32.const 42))
                (local.set $aref
                  (tarray.new $a (local.get $sref) (i32.const 2)))
                (tarray.set $a
                  (tref.cast_write (local.get $aref))
                  (i32.const 1)
                  (tref.null $s))
                (local.set $roundtrip
                  (tarray.get $a (tref.cast_read (local.get $aref)) (i32.const 0)))
                (i32.add
                  (tstruct.get $s 0 (tref.cast_read (local.get $roundtrip)))
                  (tarray.len (local.get $aref)))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let exercise = instance
        .get_typed_func::<(), i32>(&mut store, "exercise")
        .unwrap();

    assert_eq!(exercise.call(&mut store, ()).unwrap(), 44);

    let objects = store.transaction_object_table();
    let live_ids = objects.live_object_ids_for_test();

    assert_eq!(objects.live_count(), 0);
    assert!(live_ids.is_empty());
    assert!(objects.live_bridge_gc_refs_to_objects.is_empty());
    assert!(objects.object_to_live_bridge_gc_ref.is_empty());
    assert!(objects.transaction_ref_handles_to_objects.is_empty());
    assert!(objects.objects_to_transaction_ref_handles.is_empty());
}

#[test]
fn transaction_object_tarray_default_and_fixed_constructors_do_not_persist_without_publication() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray (mut f32)))
              (tfunc (export "default_get") (result f32)
                (local $aref (tref $a))
                (local.set $aref (tarray.new_default $a (i32.const 2)))
                (tarray.get $a (tref.cast_read (local.get $aref)) (i32.const 1)))
              (tfunc (export "fixed_get") (result f32)
                (local $aref (tref $a))
                (local.set $aref
                  (tarray.new_fixed $a 3
                    (f32.const 1)
                    (f32.const 2)
                    (f32.const 3)))
                (tarray.get $a (tref.cast_read (local.get $aref)) (i32.const 2))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let default_get = instance
        .get_typed_func::<(), f32>(&mut store, "default_get")
        .unwrap();
    let fixed_get = instance
        .get_typed_func::<(), f32>(&mut store, "fixed_get")
        .unwrap();

    assert_eq!(default_get.call(&mut store, ()).unwrap().to_bits(), 0);
    assert_eq!(
        fixed_get.call(&mut store, ()).unwrap().to_bits(),
        3.0f32.to_bits()
    );
    assert_eq!(store.transaction_object_table().live_count(), 0);
}

#[test]
fn pglobal_static_initializers_publish_transaction_handles_and_survive_reopen() {
    let mut config = crate::Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field i32)))
              (type $a (tarray (mut (tref null $s))))
              (pglobal $aref (mut (tref null $a))
                (tarray.new_fixed $a 2
                  (tstruct.new $s (i32.const 41))
                  (tref.null $s)))
              (tfunc (export "read") (result i32)
                (local $roundtrip (tref null $s))
                (local.set $roundtrip
                  (tarray.get $a (tref.cast_read (tglobal.get $aref)) (i32.const 0)))
                (i32.add
                  (tstruct.get $s 0 (tref.cast_read (local.get $roundtrip)))
                  (tarray.len (tglobal.get $aref))))
              (tfunc (export "replace")
                (tarray.set $a (tref.cast_write (tglobal.get $aref)) (i32.const 0)
                  (tstruct.new $s (i32.const 47)))))
            "#,
    );
    let directory = tempfile::tempdir().unwrap();
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let mut store = crate::Store::new(&engine, ());
    store
        .create_transaction_storage(&module, &memory, &log, 64)
        .unwrap();
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 43);

    let objects = store.transaction_object_table();
    assert_eq!(objects.live_count(), 2);
    assert!(objects.live_bridge_gc_refs_to_objects.is_empty());
    assert_eq!(objects.transaction_ref_handles_to_objects.len(), 2);
    let live_ids = objects.live_object_ids_for_test();
    let struct_id = live_ids
        .iter()
        .copied()
        .find(|object_id| {
            objects.payload(*object_id).unwrap()
                == ObjectPayload::Struct(vec![ObjectValue::I32(41)])
        })
        .unwrap();
    let array_id = live_ids
        .iter()
        .copied()
        .find(|object_id| {
            objects.payload(*object_id).unwrap()
                == ObjectPayload::Array(vec![
                    ObjectValue::Ref(Some(struct_id)),
                    ObjectValue::Ref(None),
                ])
        })
        .unwrap();
    assert!(objects.is_persistent(struct_id).unwrap());
    assert!(objects.is_persistent(array_id).unwrap());
    assert_eq!(
        objects.payload(struct_id).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(41)])
    );
    assert_eq!(
        objects.payload(array_id).unwrap(),
        ObjectPayload::Array(vec![
            ObjectValue::Ref(Some(struct_id)),
            ObjectValue::Ref(None)
        ])
    );
    instance
        .get_typed_func::<(), ()>(&mut store, "replace")
        .unwrap()
        .call(&mut store, ())
        .unwrap();
    assert_eq!(read.call(&mut store, ()).unwrap(), 49);
    drop(store);
    let mut reopened = crate::Store::new(&engine, ());
    reopened
        .open_transaction_storage(&module, &memory, &log)
        .unwrap();
    let recovered = crate::Instance::new(&mut reopened, &module, &[]).unwrap();
    assert_eq!(
        recovered
            .get_typed_func::<(), i32>(&mut reopened, "read")
            .unwrap()
            .call(&mut reopened, ())
            .unwrap(),
        49
    );
}

#[test]
fn transaction_native_ordinary_globals_survive_commit() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
        (module
          (type $s (tstruct (field i32)))
          (global $static (tref $s) (tstruct.new $s (i32.const 41)))
          (global $saved (mut (tref null $s)) (tref.null $s))
          (tfunc (export "save")
            (global.set $saved (tstruct.new $s (i32.const 42))))
          (tfunc (export "read") (result i32 i32)
            (tstruct.get $s 0 (tref.cast_read (global.get $static)))
            (tstruct.get $s 0 (tref.cast_read (global.get $saved)))))
    "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    instance
        .get_typed_func::<(), ()>(&mut store, "save")
        .unwrap()
        .call(&mut store, ())
        .unwrap();
    assert_eq!(
        instance
            .get_typed_func::<(), (i32, i32)>(&mut store, "read")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        (41, 42)
    );
}

#[test]
fn transaction_native_exception_payloads_are_not_gc_pointers() {
    for collector in [
        crate::Collector::Copying,
        crate::Collector::DeferredReferenceCounting,
    ] {
        let mut config = crate::Config::new();
        config
            .wasm_gc(true)
            .wasm_exceptions(true)
            .collector(collector);
        let engine = crate::Engine::new(&config).unwrap();
        let source = r#"
            (module
              (type $s (tstruct (field i32)))
              (tag $error (param (tref null $s)))
              (global $value (tref $s) (tstruct.new $s (i32.const 42)))
              (func (export "run") (param $null i32) (result i32)
                (local $caught (tref null $s))
                (local.set $caught
                  (block $handler (result (tref null $s))
                    (try_table (catch $error $handler)
                      (if (local.get $null)
                        (then (throw $error (tref.null $s))))
                      (throw $error (global.get $value)))
                    unreachable))
                (if (result i32) (local.get $null)
                  (then (tref.is_null (local.get $caught)))
                  (else (tref.eq (local.get $caught) (global.get $value))))))
        "#;
        // Payload fields hold object-table names, so offset words are
        // converted at the throw and the catch (see `exception_payload_tests`).
        let module = transaction_test_module(&engine, source);
        let mut store = crate::Store::new(&engine, ());
        let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
        let run = instance
            .get_typed_func::<i32, i32>(&mut store, "run")
            .unwrap();
        assert_eq!(run.call(&mut store, 0).unwrap(), 1);
        assert_eq!(run.call(&mut store, 1).unwrap(), 1);
    }
}

transaction_global_test! {
fn transaction_object_static_initializers_follow_active_transaction_local_lifetime(transaction_test_module) {
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field i32)))
              (type $a (tarray (mut (tref null $s))))
              (type $f32a (tarray (mut f32)))
              (tglobal $sref (mut (tref null $s))
                (tstruct.new $s (i32.const 7)))
              (tglobal $adef (mut (tref null $f32a))
                (tarray.new_default $f32a (i32.const 2)))
              (tglobal $afixed (mut (tref null $a))
                (tarray.new_fixed $a 2
                  (tstruct.new $s (i32.const 41))
                  (tref.null $s)))
              (tfunc (export "read_struct") (result i32)
                (tstruct.get $s 0 (tref.cast_read (tglobal.get $sref))))
              (tfunc (export "read_default_len") (result i32)
                (tarray.len (tglobal.get $adef)))
              (tfunc (export "read_fixed") (result i32)
                (local $roundtrip (tref null $s))
                (local.set $roundtrip
                  (tarray.get $a (tref.cast_read (tglobal.get $afixed)) (i32.const 0)))
                (i32.add
                  (tstruct.get $s 0 (tref.cast_read (local.get $roundtrip)))
                  (tarray.len (tglobal.get $afixed)))))
            "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let transaction = store.transaction_state_mut().begin().unwrap();
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let read_struct = instance
        .get_typed_func::<(), i32>(&mut store, "read_struct")
        .unwrap();
    let read_default_len = instance
        .get_typed_func::<(), i32>(&mut store, "read_default_len")
        .unwrap();
    let read_fixed = instance
        .get_typed_func::<(), i32>(&mut store, "read_fixed")
        .unwrap();

    assert_eq!(current_thread_transaction_for_test(), Some(transaction));
    assert_eq!(
        store.transaction_state().active_transaction(),
        Some(transaction)
    );
    assert_eq!(read_struct.call(&mut store, ()).unwrap(), 7);
    assert_eq!(read_default_len.call(&mut store, ()).unwrap(), 2);
    assert_eq!(read_fixed.call(&mut store, ()).unwrap(), 43);
    assert_eq!(
        store.transaction_state().active_transaction(),
        Some(transaction)
    );

    let objects = store.transaction_object_table();
    assert_eq!(objects.live_count(), 0);
    assert!(objects.live_object_ids_for_test().is_empty());
    assert!(objects.live_bridge_gc_refs_to_objects.is_empty());
    assert!(objects.object_to_live_bridge_gc_ref.is_empty());
    assert!(objects.transaction_ref_handles_to_objects.is_empty());
    assert!(objects.objects_to_transaction_ref_handles.is_empty());
    assert_eq!(
        store.transaction_state().allocated_object_count_for_test(),
        4
    );

    store.transaction_state_mut().abort().unwrap();

    assert_eq!(current_thread_transaction_for_test(), None);
    assert_eq!(store.transaction_state().active_transaction(), None);
    assert_eq!(
        store.transaction_state().allocated_object_count_for_test(),
        0
    );
    let objects = store.transaction_object_table();
    assert_eq!(objects.live_count(), 0);
    assert!(objects.live_object_ids_for_test().is_empty());
    assert!(objects.transaction_ref_handles_to_objects.is_empty());
    assert!(objects.objects_to_transaction_ref_handles.is_empty());

    let err = read_struct.call(&mut store, ()).unwrap_err();
    let debug = format!("{err:?}");
    assert!(debug.contains("null reference"), "{debug}");
    assert_eq!(current_thread_transaction_for_test(), None);

    let err = read_default_len.call(&mut store, ()).unwrap_err();
    let debug = format!("{err:?}");
    assert!(debug.contains("null reference"), "{debug}");
    assert_eq!(current_thread_transaction_for_test(), None);

    let err = read_fixed.call(&mut store, ()).unwrap_err();
    let debug = format!("{err:?}");
    assert!(debug.contains("null reference"), "{debug}");
    assert_eq!(current_thread_transaction_for_test(), None);
    assert_eq!(store.transaction_object_table().live_count(), 0);
}
}

#[test]
fn active_startup_transaction_roots_stage_until_commit() {
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let (mut store, driver) = active_startup_root_reentrant_harness(&engine);
    let commit = driver
        .get_typed_func::<(), ()>(&mut store, "commit")
        .unwrap();

    commit.call(&mut store, ()).unwrap();

    let instance = store.data().as_ref().copied().unwrap();
    let committed_global_is_null = instance
        .get_typed_func::<(), i32>(&mut store, "committed_global_is_null")
        .unwrap();
    let committed_table_is_null = instance
        .get_typed_func::<i32, i32>(&mut store, "committed_table_is_null")
        .unwrap();
    let read_global = instance
        .get_typed_func::<(), i32>(&mut store, "read_global")
        .unwrap();
    let read_table = instance
        .get_typed_func::<i32, i32>(&mut store, "read_table")
        .unwrap();

    assert_eq!(current_thread_transaction_for_test(), None);
    assert_eq!(store.transaction_state().active_transaction(), None);
    assert_eq!(
        store
            .transaction_state()
            .persistent_root_ids_for_test()
            .len(),
        3
    );
    assert_eq!(committed_global_is_null.call(&mut store, ()).unwrap(), 0);
    assert_eq!(committed_table_is_null.call(&mut store, 0).unwrap(), 0);
    assert_eq!(committed_table_is_null.call(&mut store, 1).unwrap(), 0);
    assert_eq!(committed_table_is_null.call(&mut store, 2).unwrap(), 0);
    assert_eq!(read_global.call(&mut store, ()).unwrap(), 7);
    assert_eq!(read_table.call(&mut store, 0).unwrap(), 11);
    assert_eq!(read_table.call(&mut store, 1).unwrap(), 21);
    assert_eq!(read_table.call(&mut store, 2).unwrap(), 11);
    assert_eq!(
        store
            .transaction_state()
            .persistent_root_ids_for_test()
            .len(),
        3
    );
    let objects = store.transaction_object_table();
    for expected in [
        ObjectPayload::Struct(vec![ObjectValue::I32(7)]),
        ObjectPayload::Struct(vec![ObjectValue::I32(11)]),
        ObjectPayload::Struct(vec![ObjectValue::I32(21)]),
    ] {
        let object_id = objects
            .live_object_ids_for_test()
            .into_iter()
            .find(|object_id| objects.payload(*object_id).unwrap() == expected)
            .unwrap();
        assert!(objects.is_persistent(object_id).unwrap());
    }
}

#[test]
fn active_startup_transaction_roots_abort_without_publication() {
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let (mut store, driver) = active_startup_root_reentrant_harness(&engine);
    let abort = driver
        .get_typed_func::<(), ()>(&mut store, "abort")
        .unwrap();

    abort.call(&mut store, ()).unwrap();

    let instance = store.data().as_ref().copied().unwrap();
    let committed_global_is_null = instance
        .get_typed_func::<(), i32>(&mut store, "committed_global_is_null")
        .unwrap();
    let committed_table_is_null = instance
        .get_typed_func::<i32, i32>(&mut store, "committed_table_is_null")
        .unwrap();
    let read_global = instance
        .get_typed_func::<(), i32>(&mut store, "read_global")
        .unwrap();
    let read_table = instance
        .get_typed_func::<i32, i32>(&mut store, "read_table")
        .unwrap();

    assert_eq!(current_thread_transaction_for_test(), None);
    assert_eq!(store.transaction_state().active_transaction(), None);
    assert_eq!(committed_global_is_null.call(&mut store, ()).unwrap(), 1);
    assert_eq!(committed_table_is_null.call(&mut store, 0).unwrap(), 1);
    assert_eq!(committed_table_is_null.call(&mut store, 1).unwrap(), 1);
    assert_eq!(committed_table_is_null.call(&mut store, 2).unwrap(), 1);
    assert!(
        store
            .transaction_state()
            .persistent_root_ids_for_test()
            .is_empty()
    );
    assert_eq!(store.transaction_object_table().live_count(), 0);

    let err = read_global.call(&mut store, ()).unwrap_err();
    assert!(format!("{err:?}").contains("null reference"), "{err:?}");
    let err = read_table.call(&mut store, 0).unwrap_err();
    assert!(format!("{err:?}").contains("null reference"), "{err:?}");
    let err = read_table.call(&mut store, 1).unwrap_err();
    assert!(format!("{err:?}").contains("null reference"), "{err:?}");
}

#[test]
fn native_active_telem_initializes_imported_ttable() {
    use crate::Linker;

    let engine = crate::Engine::default();
    let owner_module = transaction_test_module(
        &engine,
        r#"
            (module
              (ttable $t (export "t") 1 funcref))
        "#,
    );
    let nested_module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "" "t" (ttable $t 1 funcref))
              (func $target)
              (telem (ttable $t) (i32.const 0) func $target))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    let owner = crate::Instance::new(&mut store, &owner_module, &[]).unwrap();
    let table = owner.get_transactional_table(&mut store, "t").unwrap();
    let mut linker = Linker::new(&engine);
    linker.define(&mut store, "", "t", table).unwrap();
    linker.instantiate(&mut store, &nested_module).unwrap();

    assert_eq!(table.ty(&store).minimum(), 1);
}

#[test]
fn transaction_ttable_startup_fill_accounts_for_fuel() {
    let mut config = crate::Config::new();
    config.wasm_gc(true).consume_fuel(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field i32)))
              (ttable 4096 (tref null $s)
                (tstruct.new $s (i32.const 7))))
        "#,
    );
    let mut store = crate::Store::new(&engine, ());
    store.set_fuel(1024).unwrap();

    let err = crate::Instance::new(&mut store, &module, &[]).unwrap_err();

    assert!(format!("{err:?}").contains("fuel"), "{err:?}");
}

#[test]
fn exported_tfunc_publishing_tarray_to_pglobal_survives_reopen() {
    let mut config = crate::Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $a (tarray (mut f32)))
              (pglobal $slot (mut (tref null $a)) (tref.null $a))
              (tfunc (export "new") (result i32)
                (local $root (tref $a))
                (local $len i32)
                (local.set $root (tarray.new_default $a (i32.const 2)))
                (local.set $len (tarray.len (local.get $root)))
                (tglobal.set $slot (local.get $root))
                (local.get $len))
              (tfunc (export "read") (result f32)
                (tarray.get $a
                  (tref.cast_read (tref.as_non_null (tglobal.get $slot)))
                  (i32.const 1)))
              (tfunc (export "write") (param f32)
                (tarray.set $a (tref.cast_write (tglobal.get $slot)) (i32.const 1) (local.get 0)))
              (func (export "abort")
                (tblock
                  ((tarray.set $a (tref.cast_write (tglobal.get $slot)) (i32.const 1) (f32.const 99))
                   (tfail (i32.const 7)))
                  (else (drop)))))
            "#,
    );
    let directory = tempfile::tempdir().unwrap();
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let mut store = crate::Store::new(&engine, ());
    store
        .create_transaction_storage(&module, &memory, &log, 64)
        .unwrap();
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let new = instance
        .get_typed_func::<(), i32>(&mut store, "new")
        .unwrap();
    let read = instance
        .get_typed_func::<(), f32>(&mut store, "read")
        .unwrap();

    assert_eq!(new.call(&mut store, ()).unwrap(), 2);
    assert_eq!(read.call(&mut store, ()).unwrap().to_bits(), 0);
    let objects = store.transaction_object_table();
    assert_eq!(objects.live_count(), 1);
    let live_ids = objects.live_object_ids_for_test();
    assert_eq!(live_ids.len(), 1);
    assert!(objects.is_persistent(live_ids[0]).unwrap());
    instance
        .get_typed_func::<f32, ()>(&mut store, "write")
        .unwrap()
        .call(&mut store, 19.25)
        .unwrap();
    instance
        .get_typed_func::<(), ()>(&mut store, "abort")
        .unwrap()
        .call(&mut store, ())
        .unwrap();
    assert_eq!(
        read.call(&mut store, ()).unwrap().to_bits(),
        19.25f32.to_bits()
    );
    drop(store);
    let mut reopened = crate::Store::new(&engine, ());
    reopened
        .open_transaction_storage(&module, &memory, &log)
        .unwrap();
    let recovered = crate::Instance::new(&mut reopened, &module, &[]).unwrap();
    assert_eq!(
        recovered
            .get_typed_func::<(), f32>(&mut reopened, "read")
            .unwrap()
            .call(&mut reopened, ())
            .unwrap(),
        19.25f32
    );
}


/// Log role of a linear-memory image under the compiled logging scheme: undo
/// before-images (Zero, Undo) or Redo after-images.
fn linear_memory_image_role() -> crate::runtime::vm::TxLogEntryRole {
    if super::TransactionLoggingScheme::compiled().homes_after_commit() {
        crate::runtime::vm::TxLogEntryRole::RedoImage
    } else {
        crate::runtime::vm::TxLogEntryRole::TMemoryUndo
    }
}

mod cc;
#[cfg(feature = "transaction-mvcc")]
mod mvcc;
#[cfg(feature = "transaction-address-offset")]
mod offset;
#[cfg(not(feature = "transaction-mvcc"))]
mod single_version;
