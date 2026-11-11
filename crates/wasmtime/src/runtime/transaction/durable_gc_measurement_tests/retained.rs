//! Retained E metadata and source occupancy measurements, not a memory cap.
//!
//! The ignored matrix uses SIZES=128,1024,8192 and a same-population large-array
//! comparison (WASMTIME_GC_MEASURE_RETAINED_LARGE_ARRAY=0 omits that case).
//! Set WASMTIME_GC_MEASURE_STORAGE_DIR to an ext4 directory and
//! WASMTIME_GC_MEASURE_LEDGER to a new JSONL path. PROFILE=1 enables the existing
//! process-wide requested-allocation observer; run this exact test alone with
//! one test thread. Use a separate PROFILE=0 run for latency observations.
//! COPY_PRIMITIVES=1 enables test-only primitive timing/I/O; defaults to 0.
use super::*;
use crate::runtime::transaction::durable_gc::{ReadBudget, ScanRead};
use crate::runtime::transaction::persist::copy_measurement;
use crate::runtime::transaction::retained_view::{RetainedGraphView, RetainedViewUsage};
use crate::runtime::vm::retained::{self, RetainedObjectCut};

fn usage(usage: RetainedViewUsage) -> Value {
    json!({
        "inventory_entries": usage.inventory_entries,
        "version_entries": usage.version_entries,
        "region_slots": usage.region_slots,
        "prepared_entries": usage.prepared_entries,
        "preparing_entries": usage.preparing_entries,
        "layout_entries": usage.layout_entries,
        "struct_trace_fields": usage.struct_trace_fields,
        "inline_bytes_lower_bound": usage.inline_bytes_lower_bound,
    })
}

fn observe_peak(peak: &mut RetainedViewUsage, observed: RetainedViewUsage) {
    macro_rules! fields {
        ($($field:ident),*) => {
            $(peak.$field = peak.$field.max(observed.$field);)*
        };
    }
    fields!(
        inventory_entries,
        version_entries,
        region_slots,
        prepared_entries,
        preparing_entries,
        layout_entries,
        struct_trace_fields,
        inline_bytes_lower_bound
    );
}

fn inventory_ids(store: &Store<()>) -> Result<Vec<u64>> {
    let mut ids = None;
    store
        .transaction_state()
        .durable_log
        .with_recovered_region_snapshot(&mut |recovered, _| {
            ids = Some(
                retained::current_inventory(recovered)?
                    .versions()
                    .keys()
                    .copied()
                    .collect(),
            );
            Ok(())
        })?;
    ids.context("measurement lacks committed inventory")
}

fn capture(store: &Store<()>) -> Result<RetainedGraphView> {
    let log = &store.transaction_state().durable_log;
    let reader = log.gc_page_reader()?;
    let mut view = None;
    log.with_recovered_region_snapshot(&mut |recovered, _| {
        let cut = RetainedObjectCut::capture(recovered, &reader)?;
        view = Some(RetainedGraphView::new(recovered, &cut, &reader)?);
        Ok(())
    })?;
    view.context("measurement lacks retained E source")
}

fn standalone(store: &Store<()>, objects: usize) -> Result<(Value, RetainedViewUsage)> {
    // A real runtime permit excludes other native/durable GC and mutators for
    // the entire view lifetime. Arc ownership is not a retirement fence. No
    // public GC, transaction, or automatic scheduling runs inside this scope.
    let runtime = store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .context("measurement lacks shared runtime")?
        .clone();
    let permit = runtime.begin_persistent_gc()?;
    let ids = inventory_ids(store)?;
    assert_eq!(ids.len(), objects);
    let physical_before = physical::snapshot(store)?;
    let allocation_before = allocation_profile::snapshot()?;
    let started = Instant::now();
    let mut view = {
        let _phase = allocation_profile::gc_phase()?;
        capture(store)?
    };
    let capture_ns = nanos(started)?;
    let fresh = view.metadata_usage();
    assert_eq!(fresh.inventory_entries, objects);
    assert_eq!(fresh.version_entries, objects);
    assert_eq!(fresh.region_slots, 1);
    assert_eq!(fresh.prepared_entries, 0);
    assert_eq!(fresh.preparing_entries, 0);
    let allocation_captured = allocation_profile::snapshot()?;
    let memory_captured = process_memory();

    let first = {
        let _phase = allocation_profile::gc_phase()?;
        view.prepare_object(ids[0], ReadBudget { bytes: 56, work: 1 })?
    };
    assert!(!first.done && first.work == 1 && first.bytes == 56);
    let pending = view.metadata_usage();
    assert_eq!(pending.preparing_entries, 1);
    assert_eq!(pending.prepared_entries, 0);
    // The one scratch slot is inline and included even before it is occupied.
    assert_eq!(
        pending.inline_bytes_lower_bound,
        fresh.inline_bytes_lower_bound
    );

    let started = Instant::now();
    let (mut steps, mut bytes, mut work) = (1u64, first.bytes, first.work);
    {
        let _phase = allocation_profile::gc_phase()?;
        for &id in &ids {
            loop {
                let budget = ReadBudget {
                    bytes: 64 * 1024,
                    work: 1024,
                };
                let progress = view.prepare_object(id, budget)?;
                assert!(progress.bytes <= budget.bytes && progress.work <= budget.work);
                steps += 1;
                bytes += progress.bytes;
                work += progress.work;
                if progress.done {
                    break;
                }
                ensure!(progress.work > 0, "retained source preparation stalled");
            }
            // Check a real bounded source read, without decoding whole arrays.
            assert!(!matches!(
                view.edge_at(id, 0, ReadBudget { bytes: 20, work: 1 })?,
                ScanRead::Yield
            ));
        }
    }
    let preparation_ns = nanos(started)?;
    let prepared = view.metadata_usage();
    assert_eq!(prepared.prepared_entries, objects);
    assert_eq!(prepared.preparing_entries, 0);
    assert!(prepared.inline_bytes_lower_bound > fresh.inline_bytes_lower_bound);
    let allocation_prepared = allocation_profile::snapshot()?;
    let memory_prepared = process_memory();
    let started = Instant::now();
    {
        let _phase = allocation_profile::gc_phase()?;
        drop(view);
    }
    let drop_ns = nanos(started)?;
    let allocation_dropped = allocation_profile::snapshot()?;
    let memory_dropped = process_memory();
    let physical_after = physical::snapshot(store)?;
    assert_eq!(physical_before["totals"], physical_after["totals"]);
    drop(permit);
    Ok((
        json!({"record": "standalone_e", "fresh": usage(fresh),
            "pending": usage(pending), "prepared": usage(prepared),
            "capture_ns": capture_ns, "preparation_ns": preparation_ns, "drop_ns": drop_ns,
            "preparation_steps": steps, "preparation_bytes": bytes, "preparation_work": work,
            "allocation_before": allocation_before, "allocation_captured": allocation_captured,
            "allocation_prepared": allocation_prepared, "allocation_dropped": allocation_dropped,
            "process_memory_captured": memory_captured, "process_memory_prepared": memory_prepared,
            "process_memory_dropped": memory_dropped,
            "physical_before": physical_before, "physical_after": physical_after,
            "scope": "real runtime permit held until after view drop; no concurrent GC or transactions; complete E inventory, all sources explicitly prepared; one slot read per source, no full array traversal; snapshot/recovery setup belongs to capture operation; allocator origins are not exclusive ownership or pure E workspace"}),
        fresh,
    ))
}

fn report_phases(report: &crate::TransactionPersistentGcReport) -> Value {
    json!({
        "retained_close_nanos": report.retained_close_nanos,
        "resident_cleanup_nanos": report.resident_cleanup_nanos,
        "whole_dead_nanos": report.whole_dead_nanos,
        "mixed_clean_nanos": report.mixed_clean_nanos,
        "control_prepare_nanos": report.control_prepare_nanos,
        "control_prepare_unbounded_calls": report.control_prepare_unbounded_calls,
        "control_prepare_unbounded_nanos": report.control_prepare_unbounded_nanos,
        "control_finalize_nanos": report.control_finalize_nanos,
        "control_retire_nanos": report.control_retire_nanos,
        "forget_control_nanos": report.forget_control_nanos,
        "control_prepare_calls": report.control_prepare_calls,
        "control_finalize_calls": report.control_finalize_calls,
    })
}

fn copy_primitives(samples: Option<&[copy_measurement::Sample; 6]>) -> Value {
    let Some(samples) = samples else {
        return Value::Null;
    };
    Value::Object(
        copy_measurement::PHASES
            .iter()
            .zip(samples)
            .map(|(phase, sample)| {
                (
                    phase.name().to_owned(),
                    json!({"calls": sample.calls, "nanos": sample.nanos,
                        "read_bytes": sample.read_bytes, "write_bytes": sample.write_bytes,
                        "flush_calls": sample.flush_calls,
                        "flush_requested_bytes": sample.flush_requested_bytes,
                        "fences": sample.fences, "valid": sample.valid}),
                )
            })
            .collect(),
    )
}

fn add_copy_primitives(
    totals: &mut [copy_measurement::Sample; 6],
    samples: &[copy_measurement::Sample; 6],
) -> Result<()> {
    for (total, sample) in totals.iter_mut().zip(samples) {
        macro_rules! fields {
            ($($field:ident),*) => {
                $(total.$field = total.$field.checked_add(sample.$field)
                    .context(concat!("copy primitive aggregate overflow: ", stringify!($field)))?;)*
            };
        }
        fields!(
            calls,
            nanos,
            read_bytes,
            write_bytes,
            flush_calls,
            flush_requested_bytes,
            fences
        );
        total.valid &= sample.valid;
    }
    Ok(())
}

fn finish_interleaved(
    store: &mut Store<()>,
    instance: &Instance,
    expected: &mut [Option<i32>],
    directory: &Path,
    ledger: &mut File,
    array_length: usize,
    copy_primitives_enabled: bool,
) -> Result<Value> {
    let config = TransactionPersistentGcConfig {
        interleave_transactions: true,
        slice_bytes: 64 * 1024,
        slice_work: 1024,
        slices_per_batch: 8,
        metadata_work: 4096,
        max_slices: Some(64),
        ..Default::default()
    };
    let before_ids = inventory_ids(store)?;
    let physical_before = physical::snapshot(store)?;
    let storage_before = storage(directory)?;
    let mut peak = physical::Peak::default();
    peak.observe(&physical_before)?;
    let (mut opened, mut completed) = (false, false);
    let (mut calls, mut writes, mut exclusive_calls) = (0u64, 0u64, 0u64);
    let (mut open_ns, mut exclusive_ns, mut max_exclusive_ns) = (0u64, 0u64, 0u64);
    let (mut initial_closed_calls, mut initial_closed_ns, mut total_ns) = (0u64, 0u64, 0u64);
    let (mut synchronous_ns, mut preparation_bytes, mut copied_bytes) = (0u64, 0u64, 0u64);
    let mut phase_totals = report_phases(&Default::default());
    let mut copy_totals = copy_primitives_enabled.then(|| [copy_measurement::Sample::default(); 6]);
    let mut io_total = serde_json::Map::new();
    let mut io_counter_overflowed = false;
    let allocation_before = allocation_profile::snapshot()?;
    let mut allocation_last_open = Value::Null;
    let mut physical_last_open = Value::Null;
    let mut e_peak = RetainedViewUsage::default();
    let mut e_sampled_calls = 0u64;
    let (mut closing_inventory_peak, mut closing_keep_peak, mut closing_inline_peak) =
        (0usize, 0usize, 0usize);
    let mut combined_inline_peak = 0usize;
    let mut largest_closing_sample = Value::Null;
    let mut allocation_at_largest_closing = Value::Null;
    for _ in 0..100_000 {
        let io_before = io_measurement::snapshot();
        let copy_run = copy_primitives_enabled.then(copy_measurement::begin);
        let started = Instant::now();
        let report = {
            let _phase = allocation_profile::gc_phase()?;
            store.transaction_persistent_gc(config)?
        };
        let elapsed = nanos(started)?;
        let copy_samples = copy_run.map(copy_measurement::Run::finish);
        let io_after = io_measurement::snapshot();
        calls += 1;
        total_ns += elapsed;
        // Observe immediately after each GC call, outside its timing/allocation
        // phase. Component maxima can come from different returned boundaries;
        // the combined bound and largest-closing record are correlated samples.
        let metadata = store.transaction_state().retained_gc_metadata_usage();
        if let Some(e) = metadata.e {
            observe_peak(&mut e_peak, e);
            e_sampled_calls += 1;
        }
        closing_inventory_peak = closing_inventory_peak.max(metadata.closing_inventory_entries);
        closing_keep_peak = closing_keep_peak.max(metadata.closing_keep_entries);
        combined_inline_peak = combined_inline_peak.max(
            metadata.e.map_or(0, |e| e.inline_bytes_lower_bound)
                + metadata.closing_inline_bytes_lower_bound,
        );
        if metadata.closing_inline_bytes_lower_bound > closing_inline_peak {
            closing_inline_peak = metadata.closing_inline_bytes_lower_bound;
            // Replace this record on a new maximum; emit one allocator sample
            // associated with the largest observed closing payload, not an
            // allocator peak attributed exclusively to F.
            allocation_at_largest_closing = allocation_profile::snapshot()?;
            largest_closing_sample = json!({"call": calls,
                "e": metadata.e.map(usage),
                "inventory_entries": metadata.closing_inventory_entries,
                "keep_entries": metadata.closing_keep_entries,
                "inline_bytes_lower_bound": metadata.closing_inline_bytes_lower_bound});
        }
        synchronous_ns += report.control_capture_synchronous_nanos;
        preparation_bytes += report.source_preparation_bytes;
        copied_bytes += report.copied_bytes;
        let phases = report_phases(&report);
        for (name, total) in phase_totals.as_object_mut().unwrap() {
            *total = json!(
                total
                    .as_u64()
                    .unwrap()
                    .checked_add(phases[name].as_u64().unwrap())
                    .with_context(|| format!("retained phase aggregate overflow: {name}"))?
            );
        }
        io_counter_overflowed |= io_before.counter_overflowed || io_after.counter_overflowed;
        let io_before = io_snapshot(&io_before);
        let io_after = io_snapshot(&io_after);
        let io_change = io_delta(&io_before, &io_after)?;
        add_io(&mut io_total, &io_change)?;
        let opened_before_call = opened;
        let classification;
        // These are returned-admission classifications, not internal phase
        // boundaries. Exclusive calls include F, checkpoints and cleanup.
        if opened && (!report.transactions_allowed || report.complete) {
            classification = "exclusive_after_open";
            exclusive_calls += 1;
            exclusive_ns += elapsed;
            max_exclusive_ns = max_exclusive_ns.max(elapsed);
        } else if report.transactions_allowed && !report.complete {
            classification = "open_return";
            opened = true;
            open_ns += elapsed;
        } else {
            classification = "initial_closed";
            initial_closed_calls += 1;
            initial_closed_ns += elapsed;
        }
        // Stream observations after metadata/allocation sampling rather than
        // retain a growing history in the process whose memory we measure.
        emit(
            ledger,
            json!({
                "record": "retained_gc_call", "cycle": "interleaved",
                "objects": before_ids.len(), "array_length": array_length, "call": calls,
                "epoch": report.epoch, "elapsed_ns": elapsed, "classification": classification,
                "admission_open_seen_before_call": opened_before_call,
                "application_commits_before_call": writes,
                "transactions_allowed": report.transactions_allowed, "complete": report.complete,
                "phases": phases,
                "copy_primitives": copy_primitives(copy_samples.as_ref()),
                "control_capture_synchronous_nanos": report.control_capture_synchronous_nanos,
                "slices": report.slices, "durable_batches": report.durable_batches,
                "durable_metadata_bytes": report.durable_metadata_bytes,
                "source_preparation_bytes": report.source_preparation_bytes,
                "source_preparation_work": report.source_preparation_work,
                "copied_bytes": report.copied_bytes, "copied_objects": report.copied_objects,
                "reclaimed_chunk_events": report.reclaimed_chunks.len(),
                "control_capture_encoded_bytes": report.control_capture_encoded_bytes,
                "control_capture_encoded_records": report.control_capture_encoded_records,
                "control_retired_bytes": report.control_retired_bytes,
                "control_forget_batches": report.control_forget_batches,
                "application_io": {"before": io_before, "after": io_after, "delta": io_change},
            }),
        )?;
        ensure!(
            copy_samples
                .as_ref()
                .is_none_or(|samples| samples.iter().all(|sample| sample.valid)),
            "INVALID retained copy primitive profile; see ledger"
        );
        if let (Some(totals), Some(samples)) = (&mut copy_totals, &copy_samples) {
            add_copy_primitives(totals, samples)?;
        }
        if report.complete {
            completed = true;
            break;
        }
        if report.transactions_allowed && writes < 4 {
            if writes == 0 {
                instance
                    .get_typed_func::<(i32, i32), ()>(&mut *store, "replace")?
                    .call(&mut *store, (1, 700))?;
                expected[1] = Some(700);
            } else {
                let value = 700 + writes as i32;
                instance
                    .get_typed_func::<(i32, i32), ()>(&mut *store, "set")?
                    .call(&mut *store, (0, value))?;
                expected[0] = Some(value);
            }
            writes += 1;
            allocation_last_open = allocation_profile::snapshot()?;
            physical_last_open = physical::snapshot(store)?;
            peak.observe(&physical_last_open)?;
        }
        // Sampling all mapped blocks on every tiny call would dominate the
        // scenario. Record sampled occupancy, without claiming a true peak.
        if calls % 64 == 0 {
            peak.observe(&physical::snapshot(store)?)?;
        }
    }
    ensure!(
        completed && opened && writes > 0,
        "interleaved fixture did not finish with writers"
    );
    let allocation_complete = allocation_profile::snapshot()?;
    let physical_complete = physical::snapshot(store)?;
    peak.observe(&physical_complete)?;
    let after_ids = inventory_ids(store)?;
    assert_eq!(after_ids.len(), before_ids.len() + 1);
    assert!(e_sampled_calls > 0);
    assert_eq!(e_peak.inventory_entries, before_ids.len());
    assert_eq!(closing_inventory_peak, after_ids.len());
    assert_eq!(closing_keep_peak, after_ids.len());
    // All E objects remain represented even though replacement orphaned one.
    assert!(
        before_ids
            .iter()
            .all(|id| after_ids.binary_search(id).is_ok())
    );
    let next_io_before = io_measurement::snapshot();
    let next_copy_run = copy_primitives_enabled.then(copy_measurement::begin);
    let next_started = Instant::now();
    let next = {
        let _phase = allocation_profile::gc_phase()?;
        store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?
    };
    let next_ns = nanos(next_started)?;
    let next_copy_samples = next_copy_run.map(copy_measurement::Run::finish);
    let next_io_after = io_measurement::snapshot();
    let next_io_before = io_snapshot(&next_io_before);
    let next_io_after = io_snapshot(&next_io_after);
    let next_io_change = io_delta(&next_io_before, &next_io_after)?;
    let next_phases = report_phases(&next);
    emit(
        ledger,
        json!({
            "record": "retained_gc_call", "cycle": "next_quiescent",
            "objects": before_ids.len(), "array_length": array_length, "call": 1,
            "epoch": next.epoch, "elapsed_ns": next_ns, "classification": "next_quiescent",
            "transactions_allowed": next.transactions_allowed, "complete": next.complete,
            "phases": next_phases,
            "copy_primitives": copy_primitives(next_copy_samples.as_ref()),
            "control_capture_synchronous_nanos": next.control_capture_synchronous_nanos,
            "slices": next.slices, "durable_batches": next.durable_batches,
            "copied_bytes": next.copied_bytes, "copied_objects": next.copied_objects,
            "application_io": {"before": next_io_before, "after": next_io_after, "delta": next_io_change},
        }),
    )?;
    ensure!(
        next_copy_samples
            .as_ref()
            .is_none_or(|samples| samples.iter().all(|sample| sample.valid)),
        "INVALID retained next-quiescent copy primitive profile; see ledger"
    );
    assert!(next.complete);
    assert_eq!(inventory_ids(store)?.len(), before_ids.len());
    let mut measurement = json!({"record": "interleaved_cycle", "calls": calls, "application_commits": writes,
        "gc_call_ns_sum": total_ns, "initial_closed_calls": initial_closed_calls,
        "initial_closed_call_ns_sum": initial_closed_ns,
        "open_return_call_ns_sum": open_ns, "exclusive_after_open_calls": exclusive_calls,
        "exclusive_after_open_ns_sum": exclusive_ns, "exclusive_after_open_ns_max": max_exclusive_ns,
        "control_capture_and_reconcile_synchronous_ns": synchronous_ns,
        "source_preparation_bytes": preparation_bytes, "copied_bytes": copied_bytes,
        "application_io": {"counters": io_total, "counter_overflowed": io_counter_overflowed,
            "scope": "sum of interleaved public GC API call deltas only; excludes guest commits, verification, standalone capture and observers; locality predecessors may be outside a GC call; application requests, not device traffic; per-call phases do not attribute individual I/O operations to internal phase boundaries",
            "write_classification": "PrimitiveCallsiteV1", "dax_supported": false,
            "device_bytes_supported": false, "filesystem_operations_supported": false},
        "phase_observation_scope": "successful public GC calls; phase counters summed only across this interleaved cycle; per-call records correlate elapsed time, returned admission classification and runtime phase counters; timers may overlap or omit work, so do not sum timers into exclusive time or subtract them as a disjoint partition; ledger serialization and boundary sampling excluded from API elapsed time; active copy primitive observer overhead included; process allocation snapshots include measurement overhead",
        "next_quiescent_phases": next_phases,
        "next_quiescent_application_io": {"before": next_io_before, "after": next_io_after, "delta": next_io_change},
        "inventory_e": before_ids.len(), "inventory_f": after_ids.len(),
        "inventory_next_cycle": before_ids.len(), "next_quiescent_cycle_ns": next_ns,
        "allocation_before": allocation_before, "allocation_last_sampled_open": allocation_last_open,
        "allocation_complete": allocation_complete, "allocation_next_cycle": allocation_profile::snapshot()?,
        "e_sampled_calls": e_sampled_calls, "e_component_maxima": usage(e_peak),
        "closing_inventory_entries_max": closing_inventory_peak,
        "closing_keep_entries_max": closing_keep_peak,
        "closing_inline_bytes_lower_bound_max": closing_inline_peak,
        "combined_e_closing_inline_lower_bound_sampled_max": combined_inline_peak,
        "largest_closing_sample": largest_closing_sample,
        "allocation_at_largest_closing_sample": allocation_at_largest_closing,
        "physical_before": physical_before, "physical_last_sampled_open": physical_last_open,
        "physical_complete": physical_complete, "physical_next_cycle": physical::snapshot(store)?,
        "physical_sampled_peak": peak.json(), "storage_before": storage_before,
        "storage_next_cycle": storage(directory)?,
        "scope": "manual public GC, finite four-commit budget, observed admission flags; exclusive-after-open includes F and physical maintenance, not isolated F latency/workspace; synchronous counter also includes control capture/encoding; E and closing current-inventory/Keep counts and inline lower bounds sampled at every returned GC boundary; closing bound also includes live delta/root/handle iterator and view/frontier payloads, excludes BTree nodes, page builders, spare capacity, mappings and other owners; component maxima need not coexist; largest-closing allocator sample is whole-process requested accounting, not F-exclusive memory; internal transient states can be missed within a call; mapped pages/cache/RSS and requested allocations are distinct; sampled occupancy is not an exhaustive peak"});
    measurement["copy_primitives"] = copy_primitives(copy_totals.as_ref());
    measurement["next_quiescent_copy_primitives"] = copy_primitives(next_copy_samples.as_ref());
    measurement
        .as_object_mut()
        .unwrap()
        .extend(phase_totals.as_object().unwrap().clone());
    Ok(measurement)
}

#[test]
fn retained_metadata_real_capture_preparation_and_drop() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, graph(0))?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
        64,
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<(i32, i32, i32), ()>(&mut store, "seed")?
        .call(&mut store, (7, 8, 19))?;
    standalone(&store, 8)?;
    // Dropping the standalone view and permit must leave ordinary GC usable.
    assert!(
        store
            .transaction_persistent_gc(Default::default())?
            .complete
    );
    Ok(())
}

#[test]
#[ignore = "opt-in ext4 retained E memory/storage matrix; parent controls serial test builds"]
fn durable_gc_retained_view_measurements() -> Result<()> {
    let profile = allocation_profile::Run::begin_from_env()?;
    let storage_root = std::env::var_os(format!("{PREFIX}STORAGE_DIR"))
        .context("retained measurements require an ext4 STORAGE_DIR")?;
    let storage_root = std::path::PathBuf::from(storage_root).canonicalize()?;
    let mount = Command::new("findmnt")
        .args(["-n", "-o", "FSTYPE", "-T"])
        .arg(&storage_root)
        .output()?;
    let filesystem = String::from_utf8(mount.stdout)?.trim().to_owned();
    ensure!(
        mount.status.success() && filesystem == "ext4",
        "retained measurements require ext4, found {filesystem}"
    );
    let mut ledger = OpenOptions::new().write(true).create_new(true).open(
        std::env::var_os(format!("{PREFIX}LEDGER"))
            .context("retained measurements require a new LEDGER")?,
    )?;
    let populations: String = setting("SIZES", "128,1024,8192")?;
    let populations = populations
        .split(',')
        .map(|n| {
            let n: usize = n.trim().parse().ok().context("invalid retained SIZES")?;
            ensure!(
                (128..=8192).contains(&n),
                "retained population outside 128..8192"
            );
            Ok(n)
        })
        .collect::<Result<Vec<_>>>()?;
    let large_array: u8 = setting("RETAINED_LARGE_ARRAY", "1")?;
    ensure!(large_array <= 1, "RETAINED_LARGE_ARRAY must be 0 or 1");
    let large_length: usize = setting("RETAINED_LARGE_LENGTH", "131072")?;
    ensure!(
        (128..=1_048_576).contains(&large_length),
        "invalid RETAINED_LARGE_LENGTH"
    );
    let blocks = setting("LOG_BLOCKS", "1024")?;
    let copy_primitives_enabled: u8 = setting("COPY_PRIMITIVES", "0")?;
    ensure!(
        copy_primitives_enabled <= 1,
        "COPY_PRIMITIVES must be 0 or 1"
    );
    let copy_primitives_enabled = copy_primitives_enabled == 1;
    let mut run = json!({"record": "run", "format": "retained-view-usage-v1",
        "filesystem": filesystem, "storage_root": storage_root, "populations": populations,
        "large_array_enabled": large_array == 1, "large_array_length": large_length, "log_blocks": blocks, "allocation_profile": profile.configuration(),
        "pointer_width_bits": usize::BITS,
        "source_commit": git(&["rev-parse", "HEAD"]), "features": features(),
        "accounting": "inline size_of lower bounds count live key/value payloads, not estimated BTree nodes; exclude BTree spare/node metadata, Vec spare, layout fingerprint-index heap payload, Arc targets/shared mappings, allocator overhead, cache/RSS, collector/page-builder state and unsampled internal transients; production E and closing inventory/Keep metadata observed at returned GC boundaries; allocator snapshots separately report requested hook lifetimes; physical observations are durable block occupancy and st_blocks, not device traffic; whole-process RSS/HWM are never attributed to E or F"});
    run["copy_primitives_enabled"] = json!(copy_primitives_enabled);
    run["copy_primitives_scope"] = json!(
        "test-only thread-scoped observer active only around each public GC API call; per-call copy_primitives keyed by primitive name; interleaved_cycle copy_primitives sums only interleaved calls, next_quiescent_copy_primitives is separate; null when disabled; calls count outermost primitive invocations; nanos measures primitive wall time excluding before/after I/O snapshot overhead; whole API elapsed includes active observer overhead, but excludes Run begin/finish and ledger serialization; nested phases are ignored, so source validation inside readback is charged to readback; primitive timers cover only their scopes, are not an exhaustive partition of GC, and must not be combined with overlapping runtime phase timers; read_bytes/write_bytes/flush_calls/flush_requested_bytes count successful application requests, not device traffic; fences sums successful data and all fences; every sample.valid is required, aggregates use checked sums"
    );
    run["copy_primitives_definitions"] = json!({"allocate": "begin copy allocation", "source_validation": "validate source", "copy": "copy source bytes", "readback": "verify destination, including nested validation", "finish": "finish copy", "publish": "publish relocation"});
    emit(&mut ledger, run)?;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, graph(0))?;
    let mut reference = None;
    for (objects, length) in populations
        .iter()
        .map(|&n| (n, n))
        .chain((large_array == 1).then_some((128, large_length)))
    {
        let directory = tempfile::tempdir_in(&storage_root)?;
        // Register mappings before setup; only snapshots immediately around
        // public GC calls contribute to the reported I/O deltas.
        let _io_guard = io_measurement::begin();
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(
            &module,
            directory.path().join("memory"),
            directory.path().join("log"),
            blocks,
        )?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<(i32, i32, i32), ()>(&mut store, "seed")?
            .call(&mut store, ((objects - 1) as i32, length as i32, 19))?;
        let mut expected = (0..objects - 1)
            .map(|i| Some(19 ^ i as i32))
            .collect::<Vec<_>>();
        let (mut standalone, fresh) = standalone(&store, objects)?;
        standalone["objects"] = json!(objects);
        standalone["array_length"] = json!(length);
        standalone["filesystem_storage"] = storage(directory.path())?;
        emit(&mut ledger, standalone)?;
        if objects == 128 && length == 128 {
            reference = Some(fresh);
        } else if objects == 128 {
            if let Some(reference) = reference {
                assert_eq!(
                    fresh, reference,
                    "array length alone changed E inline metadata"
                );
            }
        }
        let mut cycle = finish_interleaved(
            &mut store,
            &instance,
            &mut expected,
            directory.path(),
            &mut ledger,
            length,
            copy_primitives_enabled,
        )?;
        cycle["objects"] = json!(objects);
        cycle["array_length"] = json!(length);
        emit(&mut ledger, cycle)?;
        // Avoid O(large array length) guest verification calls; the unchanged
        // tail aliases anchor, while every populated head is checked.
        let read = instance.get_typed_func::<i32, (i32, i32)>(&mut store, "read")?;
        for (i, value) in expected.iter().enumerate() {
            assert_eq!(read.call(&mut store, i as i32)?, (value.unwrap(), 1));
        }
        if length > expected.len() {
            assert_eq!(
                read.call(&mut store, (length - 1) as i32)?,
                (expected[0].unwrap(), 1)
            );
        }
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "alias")?
                .call(&mut store, ())?,
            1
        );
    }
    drop(module);
    drop(engine);
    let (allocation, valid) = profile.finish()?;
    emit(
        &mut ledger,
        json!({"record": "allocation_run", "allocation": allocation, "valid": valid}),
    )?;
    ensure!(valid, "INVALID retained allocation profile; see ledger");
    emit(&mut ledger, json!({"record": "complete", "passed": true}))?;
    Ok(())
}
