//! Manual observations of unsliced roots, volatile collection, and reopening.
use super::*;
#[cfg(feature = "transaction-mvcc")]
use crate::AsContextMut;
use alloc::collections::BTreeMap;
use std::time::Duration;

const ARRAY_ELEMENTS: i32 = 4096;

#[derive(Default, serde::Serialize)]
struct Calls {
    calls: u64,
    open_admission_returns: u64,
    closed_admission_returns: u64,
    complete_returns: u64,
    nanos: u128,
    max_nanos: u128,
    root_inventories: u64,
    root_handles: u64,
    root_enumeration_nanos: u64,
}

impl Calls {
    fn observe(&mut self, nanos: u128, report: &crate::TransactionPersistentGcReport) {
        self.calls += 1;
        self.open_admission_returns += u64::from(report.transactions_allowed);
        self.closed_admission_returns += u64::from(!report.transactions_allowed);
        self.complete_returns += u64::from(report.complete);
        self.nanos += nanos;
        self.max_nanos = self.max_nanos.max(nanos);
        self.root_inventories += report.root_inventories;
        self.root_handles += report.root_handles;
        self.root_enumeration_nanos += report.root_enumeration_nanos;
    }
}

#[derive(Default, serde::Serialize)]
struct ClosedAdmissionWindows {
    count: u64,
    total_nanos: u128,
    max_nanos: u128,
}

impl ClosedAdmissionWindows {
    fn observe(&mut self, elapsed: Duration) {
        let nanos = elapsed.as_nanos();
        self.count += 1;
        self.total_nanos += nanos;
        self.max_nanos = self.max_nanos.max(nanos);
    }
}

#[test]
#[ignore = "manual file-backed roots, reachable volatile records, and reopen pause audit"]
fn gc_pause_audit() -> Result<()> {
    let (engine, _) = engine()?;
    for (name, root_slots, volatile_records) in [
        ("control", 0, 1),
        ("root_slots", 4096, 1),
        ("reachable_records", 0, 4096),
    ] {
        let module = audit_module(&engine, root_slots)?;
        for collector in [
            TransactionPersistentCollector::RetainedGraph,
            TransactionPersistentCollector::ParallelSnapshot,
        ] {
            if !collector.is_available() {
                continue;
            }
            for trial in 1..=3 {
                measure_pause(
                    &engine,
                    &module,
                    name,
                    root_slots,
                    volatile_records,
                    collector,
                    trial,
                )?;
            }
        }
    }
    Ok(())
}

fn audit_module(engine: &Engine, root_slots: i32) -> Result<Module> {
    // Preserve the existing persistent alias graph. Use an ordinary table:
    // checked file storage deliberately rejects transactional `ttable`s.
    let mut wat = INTERLEAVED.trim_end().strip_suffix(')').unwrap().to_owned();
    wat.push_str(&format!(
        r#"
  (table $audit_roots {root_slots} tanyref)
  (tfunc (export "audit_left") (result tanyref) (tglobal.get $left))
  (func (export "audit_fill_roots") (param tanyref)
    (table.fill $audit_roots (i32.const 0) (local.get 0) (i32.const {root_slots})))
  (func (export "audit_check_roots") (param tanyref) (result i32)
    (local $i i32) (local $matches i32)
    (block $done (loop $scan
      (br_if $done (i32.ge_u (local.get $i) (i32.const {root_slots})))
      (local.set $matches (i32.add (local.get $matches)
        (tref.eq
          (tref.cast (tref null $N) (table.get $audit_roots (local.get $i)))
          (tref.cast (tref null $N) (local.get 0)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br $scan)))
    (local.get $matches))
  (tfunc (export "audit_extend_volatile") (param $count i32)
    (local $i i32)
    (local.set $i (i32.const 1))
    (block $done (loop $fill
      (br_if $done (i32.ge_u (local.get $i) (local.get $count)))
      (tglobal.set $volatile (tstruct.new $N (local.get $i) (tglobal.get $volatile)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br $fill))))
  (tfunc (export "audit_volatile") (result i32 i32)
    (local $node (tref null $N)) (local $count i32) (local $sum i32)
    (local.set $node (tglobal.get $volatile))
    (block $done (loop $scan
      (br_if $done (tref.is_null (local.get $node)))
      (local.set $count (i32.add (local.get $count) (i32.const 1)))
      (local.set $sum (i32.add (local.get $sum)
        (tstruct.get $N $v (tref.cast_read (local.get $node)))))
      (local.set $node (tstruct.get $N $next (tref.cast_read (local.get $node))))
      (br $scan)))
    (local.get $count) (local.get $sum)))
"#
    ));
    Module::new(engine, wat)
}

fn check_live(
    store: &mut Store<()>,
    instance: &Instance,
    root_slots: i32,
    volatile_records: i32,
) -> Result<serde_json::Value> {
    let value = result(store, instance, "value")?;
    let alias = result(store, instance, "alias")?;
    let volatile = instance
        .get_typed_func::<(), (i32, i32)>(&mut *store, "audit_volatile")?
        .call(&mut *store, ())?;
    let matches = {
        let mut scope = RootScope::new(&mut *store);
        let left = instance
            .get_typed_func::<(), Option<TransactionAnyRef>>(&mut scope, "audit_left")?
            .call(&mut scope, ())?;
        instance
            .get_typed_func::<Option<TransactionAnyRef>, i32>(&mut scope, "audit_check_roots")?
            .call(&mut scope, left)?
    };
    assert_eq!((value, alias, matches), (10, 1, root_slots));
    assert_eq!(
        volatile,
        (
            volatile_records,
            30 + volatile_records * (volatile_records - 1) / 2
        )
    );
    Ok(serde_json::json!({
        "value": value, "alias": alias, "table_matches": matches,
        "volatile_length": volatile.0, "volatile_sum": volatile.1,
    }))
}

#[cfg(feature = "transaction-mvcc")]
fn mvcc_chains(store: &mut Store<()>) -> Result<Option<usize>> {
    Ok(Some(
        store
            .as_context_mut()
            .0
            .transaction_region_runtime()
            .visibility()
            .runtime()
            .total_version_chain_count_for_test()?,
    ))
}

#[cfg(not(feature = "transaction-mvcc"))]
fn mvcc_chains(_store: &mut Store<()>) -> Result<Option<usize>> {
    Ok(None)
}

fn measure_pause(
    engine: &Engine,
    module: &Module,
    workload: &str,
    root_slots: i32,
    volatile_records: i32,
    collector: TransactionPersistentCollector,
    trial: u32,
) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut profile = file_profile(
        directory.path(),
        TransactionStorageMode::Create { log_blocks: 256 },
    );
    profile.persistent_collector = collector;
    let mut store = Store::new(engine, ());
    store.configure_transaction_components(module, &profile)?;
    let instance = Instance::new(&mut store, module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, ARRAY_ELEMENTS)?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "audit_extend_volatile")?
        .call(&mut store, volatile_records)?;
    // Each conversion allocates a separate registered cell. Cloning one owned
    // handle would share its cell and would not create the intended root load.
    let host_roots = {
        let mut scope = RootScope::new(&mut store);
        let left = instance
            .get_typed_func::<(), Option<TransactionAnyRef>>(&mut scope, "audit_left")?
            .call(&mut scope, ())?
            .context("missing left root")?;
        instance
            .get_typed_func::<Option<TransactionAnyRef>, ()>(&mut scope, "audit_fill_roots")?
            .call(&mut scope, Some(left))?;
        (0..root_slots)
            .map(|_| left.to_owned_rooted(&mut scope))
            .collect::<Result<Vec<_>>>()?
    };
    let before = check_live(&mut store, &instance, root_slots, volatile_records)?;
    let initial_objects = all_versions(&store)?.len();
    let initial_blocks = occupied_payload_blocks(&store)?;
    let chains_before = mvcc_chains(&mut store)?;
    let start = Instant::now();
    let volatile = store.transaction_gc()?;
    let volatile_nanos = start.elapsed().as_nanos();
    let chains_after = mvcc_chains(&mut store)?;
    assert!(!volatile.deferred);
    assert_eq!(volatile.reclaimed_objects, 0);
    assert_eq!(
        volatile.live_objects,
        initial_objects + volatile_records as usize
    );
    let after_volatile = check_live(&mut store, &instance, root_slots, volatile_records)?;

    let config = TransactionPersistentGcConfig {
        interleave_transactions: !<crate::runtime::transaction::SelectedGcFormat as crate::runtime::transaction::GcRecordFormat>::GC_MOVING_EPOCH,
        slice_bytes: 4096,
        slice_work: 128,
        max_slices: Some(1),
        ..Default::default()
    };
    let mut phases = BTreeMap::<String, Calls>::new();
    let mut before_admission = Calls::default();
    let mut admitted = Calls::default();
    let mut closing = Calls::default();
    let mut first_call_nanos = None;
    let mut max_public_call_nanos = 0;
    let mut first_admission_nanos = None;
    let mut closing_span_start = None;
    let mut closed_window_start = None;
    let mut closed_windows = ClosedAdmissionWindows::default();
    let mut synchronous_capture_nanos = 0u64;
    let mut finalize_nanos = 0u64;
    let mut slices = 0u64;
    let cycle_start = Instant::now();
    let (final_report, cycle_finished) = loop {
        let phase = store.transaction_state().durable_gc_phase().to_owned();
        let start = Instant::now();
        let report = store.transaction_persistent_gc(config)?;
        let finished = Instant::now();
        let nanos = finished.duration_since(start).as_nanos();
        if first_call_nanos.is_none() {
            first_call_nanos = Some(nanos);
            // Include the initiating capture call in the first window, even
            // if it can reopen admission before its first return.
            closed_window_start = Some(start);
        }
        max_public_call_nanos = max_public_call_nanos.max(nanos);
        if !report.transactions_allowed {
            closed_window_start.get_or_insert(start);
        } else if let Some(start) = closed_window_start.take() {
            // Open F preparation ends a window just like open E tracing.
            // Later closed returns begin a separate window; do not bridge
            // over an opportunity for application admission.
            closed_windows.observe(finished.duration_since(start));
        }
        phases.entry(phase).or_default().observe(nanos, &report);
        synchronous_capture_nanos += report.control_capture_synchronous_nanos;
        finalize_nanos += report.control_finalize_nanos;
        slices += report.slices;
        if first_admission_nanos.is_none() {
            before_admission.observe(nanos, &report);
            if report.transactions_allowed && !report.complete {
                first_admission_nanos = Some(finished.duration_since(cycle_start).as_nanos());
            }
        } else if report.transactions_allowed && !report.complete {
            admitted.observe(nanos, &report);
        } else {
            closing_span_start.get_or_insert(start);
            closing.observe(nanos, &report);
        }
        if report.complete {
            assert!(report.transactions_allowed);
            break (report, finished);
        }
        ensure!(
            cycle_start.elapsed() < Duration::from_secs(120),
            "pause audit GC timed out"
        );
        if report.slices == 0 {
            std::thread::yield_now();
        }
    };
    let cycle_nanos = cycle_finished.duration_since(cycle_start).as_nanos();
    // Preserve the old span for comparison, but label it as spanning any open
    // preparation intervals and the E-completion/full-rebase handoff as well.
    let closing_span_including_open_admissions_nanos =
        closing_span_start.map(|start| cycle_finished.duration_since(start).as_nanos());
    let after_persistent = check_live(&mut store, &instance, root_slots, volatile_records)?;
    let final_objects = all_versions(&store)?.len();
    assert_eq!(initial_objects, final_objects);
    let final_blocks = occupied_payload_blocks(&store)?;
    let mut file_bytes = BTreeMap::new();
    for entry in std::fs::read_dir(directory.path())? {
        let entry = entry?;
        file_bytes.insert(
            entry.file_name().to_string_lossy().into_owned(),
            entry.metadata()?.len(),
        );
    }
    drop(host_roots);
    drop(store);

    let mut reopened = Store::new(engine, ());
    profile.storage = file_profile(directory.path(), TransactionStorageMode::Open).storage;
    let start = Instant::now();
    reopened.configure_transaction_components(module, &profile)?;
    let reopen_nanos = start.elapsed().as_nanos();
    let start = Instant::now();
    let instance = Instance::new(&mut reopened, module, &[])?;
    let instantiate_nanos = start.elapsed().as_nanos();
    let reopened_value = result(&mut reopened, &instance, "value")?;
    let reopened_alias = result(&mut reopened, &instance, "alias")?;
    assert_eq!((reopened_value, reopened_alias), (10, 1));
    assert_eq!(all_versions(&reopened)?.len(), final_objects);
    // Keep each macro expansion small while retaining the flat output schema.
    let mut observation = serde_json::json!({
            "schema_version": 2,
            "workload": workload, "trial": trial, "collector": format!("{collector:?}"),
            "offset": matches!(
                crate::TransactionBuildComponents::compiled().addressing,
                crate::TransactionAddressingMode::PersistentOffset
            ),
            "moving": <crate::runtime::transaction::SelectedGcFormat as crate::runtime::transaction::GcRecordFormat>::GC_MOVING_EPOCH,
            "mvcc": matches!(
                crate::TransactionBuildComponents::compiled().visibility,
                crate::TransactionVisibilityMode::Mvcc
            ),
            "owned_host_roots": root_slots, "wasm_table_slots": root_slots,
            "volatile_records": volatile_records, "persistent_array_elements": ARRAY_ELEMENTS,
            "slice_bytes": config.slice_bytes, "slice_work": config.slice_work,
            "volatile_gc": {
                "nanos": volatile_nanos, "live_objects": volatile.live_objects,
                "reclaimed_objects": volatile.reclaimed_objects,
                "retained_records": volatile.retained_records, "reclaimed_records": volatile.reclaimed_records,
                "record_bytes": volatile.volatile_record_bytes, "capacity_bytes": volatile.volatile_capacity_bytes,
                "mvcc_chains_before": chains_before, "mvcc_chains_after": chains_after,
                "isolated_rebase_nanos": null,
            },
            "initial_persistent_objects": initial_objects, "final_persistent_objects": final_objects,
            "initial_occupied_payload_bytes": initial_blocks * BLOCK_SIZE as u64,
            "final_occupied_payload_bytes": final_blocks * BLOCK_SIZE as u64, "file_bytes": file_bytes,
            "reopen_nanos": reopen_nanos, "instantiate_nanos": instantiate_nanos,
            "outputs": { "before": before, "after_volatile": after_volatile,
                "after_persistent": after_persistent, "reopened_value": reopened_value, "reopened_alias": reopened_alias },
            "scope": "report-based closed windows split on every open return; max public call includes open-return calls; closing span includes open preparation; warm-cache reopen; repeated root inventories; rebase not isolated; no hard pause, peak RAM, or device IO claim",
    });
    let serde_json::Value::Object(measurements) = serde_json::json!({
        "first_call_nanos": first_call_nanos, "cycle_nanos": cycle_nanos, "slices": slices,
        "max_public_call_nanos": max_public_call_nanos,
        "closed_admission_windows": closed_windows,
        "first_admission_wall_nanos": first_admission_nanos,
        "closing_span_including_open_admissions_nanos": closing_span_including_open_admissions_nanos,
        "before_first_admission": before_admission, "admitted": admitted, "closing": closing,
        "by_entry_phase": phases, "synchronous_capture_nanos": synchronous_capture_nanos,
        "control_finalize_nanos": finalize_nanos, "marked_objects": final_report.marked_objects,
        "copied_objects": final_report.copied_objects, "copied_bytes": final_report.copied_bytes,
    }) else {
        unreachable!("measurement fields are a JSON object");
    };
    observation.as_object_mut().unwrap().extend(measurements);
    println!("gc_pause_audit {observation}");
    Ok(())
}
