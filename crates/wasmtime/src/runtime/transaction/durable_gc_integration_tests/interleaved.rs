use super::*;
use crate::{
    TransactionComponentConfig, TransactionPersistentCollector, TransactionStorageConfig,
    TransactionStorageMode,
};

mod baseline;

// Direct-offset reservations support a single native region.
#[cfg(not(feature = "transaction-address-offset"))]
mod multi;
#[cfg(not(feature = "transaction-mvcc"))]
mod single_version_failure;

const INTERLEAVED: &str = r#"
(module
  (rec
    (type $N (tstruct (field $v (mut i32)) (field $next (mut (tref null $N)))))
    (type $A (tarray (mut (tref null $N)))))
  (pglobal $left (mut (tref null $N)) (tref.null $N))
  (pglobal $right (mut (tref null $N)) (tref.null $N))
  (pglobal $array (mut (tref null $A)) (tref.null $A))
  (pglobal $promoted (mut (tref null $N)) (tref.null $N))
  (pglobal $extra (mut (tref null $N)) (tref.null $N))
  (tglobal $volatile (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed") (param $length i32)
    (local $x (tref null $N))
    (local.set $x (tstruct.new $N (i32.const 7) (tref.null $N)))
    (tglobal.set $left (tstruct.new $N (i32.const 10) (local.get $x)))
    (tglobal.set $right (tstruct.new $N (i32.const 20) (tref.null $N)))
    (tglobal.set $volatile (tstruct.new $N (i32.const 30) (tref.null $N)))
    (tglobal.set $array (tarray.new $A (tglobal.get $left) (local.get $length))))
  (tfunc (export "move")
    (tstruct.set $N $next (tref.cast_write (tglobal.get $right))
      (tstruct.get $N $next (tref.cast_read (tglobal.get $left))))
    (tstruct.set $N $next (tref.cast_write (tglobal.get $left)) (tref.null $N))
    (tarray.set $A (tref.cast_write (tglobal.get $array)) (i32.const 1) (tglobal.get $right)))
  (tfunc (export "set") (param i32)
    (tstruct.set $N $v (tref.cast_write (tglobal.get $left)) (local.get 0)))
  (tfunc (export "drop_edges")
    (tstruct.set $N $next (tref.cast_write (tglobal.get $left)) (tref.null $N))
    (tstruct.set $N $next (tref.cast_write (tglobal.get $right)) (tref.null $N)))
  (tfunc (export "replace_array") (param i32)
    (tglobal.set $array (tarray.new $A (tglobal.get $left) (local.get 0)))
    (tarray.set $A (tref.cast_write (tglobal.get $array)) (i32.const 1) (tglobal.get $right)))
  (tfunc (export "promote") (tglobal.set $promoted (tglobal.get $volatile)))
  (tfunc (export "extra")
    (tglobal.set $extra (tstruct.new $N (i32.const 123) (tglobal.get $left))))
  (tfunc (export "clear_extra") (tglobal.set $extra (tref.null $N)))
  (tfunc (export "abort")
    (tstruct.set $N $v (tref.cast_write (tglobal.get $left)) (i32.const 99999))
    (tglobal.set $extra (tstruct.new $N (i32.const 666) (tref.null $N)))
    unreachable)
  (tfunc (export "value") (result i32)
    (tstruct.get $N $v (tref.cast_read (tglobal.get $left))))
  (tfunc (export "moved") (result i32)
    (tstruct.get $N $v (tref.cast_read
      (tstruct.get $N $next (tref.cast_read (tglobal.get $right))))))
  (tfunc (export "promoted") (result i32)
    (tstruct.get $N $v (tref.cast_read (tglobal.get $promoted))))
  (tfunc (export "promotion_alias") (result i32)
    (tref.eq (tglobal.get $volatile) (tglobal.get $promoted)))
  (tfunc (export "alias") (result i32)
    (tref.eq (tglobal.get $left)
      (tarray.get $A (tref.cast_read (tglobal.get $array)) (i32.const 0))))
  (tfunc (export "array_other") (result i32)
    (tref.eq (tglobal.get $right)
      (tarray.get $A (tref.cast_read (tglobal.get $array)) (i32.const 1)))))
"#;

fn engine() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, INTERLEAVED)?;
    Ok((engine, module))
}

fn increments() -> TransactionPersistentGcConfig {
    TransactionPersistentGcConfig {
        interleave_transactions: true,
        slice_bytes: 256,
        slice_work: 8,
        slices_per_batch: 8,
        metadata_work: 64,
        max_slices: Some(1),
        ..Default::default()
    }
}

fn check_completion_epoch(report: &super::super::TransactionPersistentGcReport, trace_epoch: u64) {
    assert!(report.complete);
    assert_eq!(report.epoch, trace_epoch);
    if <crate::runtime::transaction::SelectedGcFormat as crate::runtime::transaction::GcRecordFormat>::GC_MOVING_EPOCH {
        assert!(report.copied_objects > 0);
    }
}

fn drive_open(store: &mut Store<()>) -> Result<super::super::TransactionPersistentGcReport> {
    for _ in 0..100_000 {
        let report = store.transaction_persistent_gc(increments())?;
        ensure!(
            !report.complete,
            "fixture ended before an open marking interval"
        );
        if report.transactions_allowed {
            return Ok(report);
        }
    }
    bail!("interleaved marking never opened admission")
}

fn result(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, name)?
        .call(store, ())
}

fn all_versions(store: &Store<()>) -> Result<alloc::collections::BTreeMap<u64, u32>> {
    let mut versions = None;
    store
        .transaction_state()
        .durable_log
        .with_recovered_region_snapshot(&mut |recovered, _| {
            versions = Some(
                crate::runtime::vm::retained::current_inventory(recovered)?
                    .versions()
                    .clone(),
            );
            Ok(())
        })?;
    versions.context("missing committed inventory")
}

fn occupied_payload_blocks(store: &Store<()>) -> Result<u64> {
    let reader = store.transaction_state().durable_log.gc_page_reader()?;
    let mut occupied = 0;
    for region in 0..reader.region_count()? {
        occupied += reader.with_region_view(region, |view| {
            let mut count = 0;
            for block in 0..view.num_blocks() {
                let meta = view.block_meta(u32::try_from(block)?)?;
                if meta.kind()? as u8 != 4 && meta.is_active_or_sealed()? {
                    count += 1;
                }
            }
            Ok(count)
        })?;
    }
    Ok(occupied)
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn interleaved_gc_commits_abort_promotion_identity_and_eventual_reclamation() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine()?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(&module, &memory, &log, 256)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 256)?;
    let opened = drive_open(&mut store)?;
    let occupied_e = occupied_payload_blocks(&store)?;
    instance
        .get_typed_func::<(), ()>(&mut store, "move")?
        .call(&mut store, ())?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "replace_array")?
        .call(&mut store, 64)?;
    let before_promotion = all_versions(&store)?;
    instance
        .get_typed_func::<(), ()>(&mut store, "promote")?
        .call(&mut store, ())?;
    assert_eq!(result(&mut store, &instance, "promotion_alias")?, 1);
    let before = all_versions(&store)?;
    let promoted = *before
        .keys()
        .find(|id| !before_promotion.contains_key(id))
        .context("promotion not published")?;
    assert!(
        promoted
            < store
                .transaction_state()
                .durable_gc_allocation_frontier()
                .unwrap(),
        "fixture must promote an existing identity below the E allocation frontier"
    );
    instance
        .get_typed_func::<(), ()>(&mut store, "extra")?
        .call(&mut store, ())?;
    let after = all_versions(&store)?;
    let extra = *after
        .keys()
        .find(|id| !before.contains_key(id))
        .context("extra not persisted")?;
    instance
        .get_typed_func::<(), ()>(&mut store, "clear_extra")?
        .call(&mut store, ())?;
    let before_abort = all_versions(&store)?;
    assert!(
        instance
            .get_typed_func::<(), ()>(&mut store, "abort")?
            .call(&mut store, ())
            .is_err()
    );
    assert_eq!(all_versions(&store)?, before_abort);
    let mut writes = 0;
    let mut expected = 10;
    let mut saw_closing = false;
    let mut completed = false;
    let mut calls = 0;
    let mut max_open_ns = 0;
    let mut max_exclusive_ns = 0;
    let mut exclusive_total_ns = 0;
    let mut metadata_bytes = 0;
    let mut retired_bytes = 0;
    let mut occupied_peak = occupied_e;
    for _ in 0..100_000 {
        let started = std::time::Instant::now();
        let report = store.transaction_persistent_gc(increments())?;
        let elapsed = started.elapsed().as_nanos();
        calls += 1;
        if report.transactions_allowed && !report.complete {
            max_open_ns = max_open_ns.max(elapsed);
        } else {
            max_exclusive_ns = max_exclusive_ns.max(elapsed);
            exclusive_total_ns += elapsed;
        }
        metadata_bytes += report.durable_metadata_bytes;
        retired_bytes += report.control_retired_bytes;
        occupied_peak = occupied_peak.max(occupied_payload_blocks(&store)?);
        if report.complete {
            check_completion_epoch(&report, opened.epoch);
            assert!(report.transactions_allowed);
            completed = true;
            break;
        }
        assert_eq!(report.epoch, opened.epoch);
        if report.transactions_allowed {
            expected = 100 + writes;
            instance
                .get_typed_func::<i32, ()>(&mut store, "set")?
                .call(&mut store, expected)?;
            writes += 1;
        } else {
            saw_closing = true;
        }
    }
    assert!(completed && writes > 0 && saw_closing);
    assert_eq!(result(&mut store, &instance, "value")?, expected);
    assert_eq!(result(&mut store, &instance, "moved")?, 7);
    assert_eq!(result(&mut store, &instance, "promoted")?, 30);
    assert_eq!(result(&mut store, &instance, "promotion_alias")?, 1);
    assert_eq!(result(&mut store, &instance, "alias")?, 1);
    assert_eq!(result(&mut store, &instance, "array_other")?, 1);
    assert!(
        all_versions(&store)?.contains_key(&extra),
        "post-E floating object must survive this cycle"
    );
    let occupied_f = occupied_payload_blocks(&store)?;
    // A later quiescent cycle has no publication protection for that floating
    // object, so it must now be collectible.
    assert!(
        store
            .transaction_persistent_gc(TransactionPersistentGcConfig::default())?
            .complete
    );
    assert!(!all_versions(&store)?.contains_key(&extra));
    println!(
        "interleaved_gc_observation {}",
        serde_json::json!({
            "calls_after_open": calls, "application_write_calls": writes,
            "max_marking_call_ns": max_open_ns.to_string(),
            "max_exclusive_call_ns": max_exclusive_ns.to_string(),
            "exclusive_call_time_sum_ns": exclusive_total_ns.to_string(),
            "gc_metadata_payload_bytes_after_open": metadata_bytes,
            "control_retired_bytes": retired_bytes,
            "occupied_payload_blocks_e": occupied_e,
            "occupied_payload_blocks_peak_sampled": occupied_peak,
            "occupied_payload_blocks_f": occupied_f,
            "occupied_payload_blocks_next_cycle": occupied_payload_blocks(&store)?,
            "scope": "finite correctness fixture; debug build; sampled existing metadata outside timed GC calls; excludes initial capture; not a device traffic, hard pause, peak RAM, or power-loss claim"
        })
    );
    drop(store);
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(result(&mut reopened, &instance, "value")?, expected);
    assert_eq!(result(&mut reopened, &instance, "moved")?, 7);
    assert_eq!(result(&mut reopened, &instance, "alias")?, 1);
    Ok(())
}

fn crash_round(
    directory: &std::path::Path,
    round: u32,
    phase: &str,
    collector: TransactionPersistentCollector,
) -> Result<()> {
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "runtime::transaction::durable_gc_integration_tests::interleaved::interleaved_gc_crash_child",
            "--ignored",
            "--nocapture",
        ])
        .env("WASMTIME_INTERLEAVED_GC_DIR", directory)
        .env("WASMTIME_INTERLEAVED_GC_ROUND", round.to_string())
        .env("WASMTIME_INTERLEAVED_GC_PHASE", phase)
        .env(
            "WASMTIME_INTERLEAVED_GC_PARALLEL",
            if collector == TransactionPersistentCollector::ParallelSnapshot { "1" } else { "0" },
        )
        .output()?;
    assert_eq!(
        output.status.code(),
        Some(73),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    Ok(())
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn interleaved_gc_host_handoff_and_durable_mode_survive_root_removal() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (engine, module) = super::engine_and_module()?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
        256,
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 91)?;
    drive_open(&mut store)?;
    // Acquire a safe typed host alias after E and remove all persistent roots.
    let reference = {
        let mut scope = RootScope::new(&mut store);
        instance
            .get_typed_func::<(), Option<TransactionAnyRef>>(&mut scope, "get")?
            .call(&mut scope, ())?
            .unwrap()
            .to_owned_rooted(&mut scope)?
    };
    instance
        .get_typed_func::<(), ()>(&mut store, "clear")?
        .call(&mut store, ())?;
    let mut config = increments();
    config.interleave_transactions = false; // Resume mode comes from the durable cycle.
    let mut complete = false;
    for _ in 0..100_000 {
        let report = store.transaction_persistent_gc(config)?;
        if report.complete {
            complete = true;
            break;
        }
        if report.transactions_allowed {
            let mut scope = RootScope::new(&mut store);
            let alias = reference.to_rooted(&mut scope)?;
            assert_eq!(
                instance
                    .get_typed_func::<Option<TransactionAnyRef>, i32>(&mut scope, "read")?
                    .call(&mut scope, Some(alias))?,
                91
            );
        }
    }
    assert!(complete);
    {
        let mut scope = RootScope::new(&mut store);
        let alias = reference.to_rooted(&mut scope)?;
        assert_eq!(
            instance
                .get_typed_func::<Option<TransactionAnyRef>, i32>(&mut scope, "read")?
                .call(&mut scope, Some(alias))?,
            91
        );
    }
    drop(reference);
    assert!(
        store
            .transaction_persistent_gc(TransactionPersistentGcConfig::default())?
            .complete
    );
    assert!(all_versions(&store)?.is_empty());
    Ok(())
}

fn file_profile(
    directory: &std::path::Path,
    mode: TransactionStorageMode,
) -> TransactionComponentConfig {
    TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: directory.join("memory"),
        log_path: directory.join("log"),
        mode,
    })
}

fn reject_incompatible_gc_format(
    store: &mut Store<()>,
    module: &Module,
    directory: &std::path::Path,
    profile: &TransactionComponentConfig,
) -> Result<()> {
    use crate::runtime::vm::block_region::io_measurement;

    let path = directory.join("log.module");
    let original = std::fs::read(&path)?;
    let mut incompatible = original.clone();
    // Manifest header: magic\0, backend tag, format tag (collector recovery
    // format | logging-scheme bits), identity length. Identity bytes are
    // variable-sized and precede the exact Wasm bytes.
    let tag = crate::runtime::transaction::reopen::MANIFEST_FORMAT_OFFSET;
    let logging = crate::runtime::transaction::TransactionLoggingScheme::compiled().manifest_bits();
    assert_eq!(
        incompatible[tag],
        profile.persistent_collector.recovery_format() | logging
    );
    let format = incompatible[tag] & !logging;
    incompatible[tag] = (if format == 3 { 2 } else { 3 }) | logging;
    std::fs::write(&path, &incompatible)?;
    let _measure = io_measurement::begin();
    let error = store.configure_transaction_components(module, profile);
    let io = io_measurement::snapshot();
    std::fs::write(&path, original)?;
    assert!(
        error
            .unwrap_err()
            .to_string()
            .contains("persistent GC recovery format mismatch")
    );
    assert_eq!(io.read_attempted_calls, 0);
    assert_eq!(io.write_attempted_calls, 0);
    assert_eq!(io.fence_data_attempted_calls, 0);
    assert_eq!(io.fence_all_attempted_calls, 0);
    Ok(())
}

fn reject_swapped_collector_sidecar(
    module: &Module,
    directory: &std::path::Path,
    open: &TransactionComponentConfig,
) -> Result<()> {
    let other = match open.persistent_collector {
        TransactionPersistentCollector::RetainedGraph => {
            TransactionPersistentCollector::ParallelSnapshot
        }
        TransactionPersistentCollector::ParallelSnapshot
        | TransactionPersistentCollector::Reference => {
            TransactionPersistentCollector::RetainedGraph
        }
    };
    if !other.is_available() {
        return Ok(());
    }
    let path = directory.join("log.module");
    let original = std::fs::read(&path)?;
    let mut swapped = original.clone();
    // The manifest format byte also carries the logging-scheme bits; swap only
    // the collector's recovery format so the forged sidecar passes the format
    // check and reaches the durable mark-format check.
    let tag = crate::runtime::transaction::reopen::MANIFEST_FORMAT_OFFSET;
    let logging = crate::runtime::transaction::TransactionLoggingScheme::compiled().manifest_bits();
    assert_eq!(original[tag], open.persistent_collector.recovery_format() | logging);
    swapped[tag] = other.recovery_format() | logging;
    std::fs::write(&path, swapped)?;
    let mut wrong = open.clone();
    wrong.persistent_collector = other;
    let result = Store::new(module.engine(), ()).configure_transaction_components(module, &wrong);
    std::fs::write(&path, original)?;
    assert!(format!("{:#}", result.unwrap_err()).contains("durable GC mark format differs"));
    Ok(())
}

#[test]
#[ignore]
fn interleaved_gc_crash_child() -> Result<()> {
    let directory = std::path::PathBuf::from(
        std::env::var_os("WASMTIME_INTERLEAVED_GC_DIR").context("child storage missing")?,
    );
    let round: u32 = std::env::var("WASMTIME_INTERLEAVED_GC_ROUND")?.parse()?;
    let phase = std::env::var("WASMTIME_INTERLEAVED_GC_PHASE")?;
    let parallel = std::env::var("WASMTIME_INTERLEAVED_GC_PARALLEL")? == "1";
    let collector = if parallel {
        TransactionPersistentCollector::ParallelSnapshot
    } else {
        TransactionPersistentCollector::RetainedGraph
    };
    let (engine, module) = engine()?;
    let mut store = Store::new(&engine, ());
    let mut open = file_profile(&directory, TransactionStorageMode::Open);
    open.persistent_collector = collector;
    store.configure_transaction_components(&module, &open)?;
    drive_open(&mut store)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<(), ()>(&mut store, "drop_edges")?
        .call(&mut store, ())?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "set")?
        .call(&mut store, 500 + round as i32)?;
    let mut batches = 0;
    let mut gc = increments();
    if parallel && phase == "mark" {
        // Interrupt a durable subset before the complete E certificate.
        gc.slice_work = 1;
        gc.metadata_work = 1;
    }
    for _ in 0..100_000 {
        let report = store.transaction_persistent_gc(gc)?;
        ensure!(!report.complete, "crash target missed before completion");
        batches += report.durable_batches;
        let (closing, sealed) = store.transaction_state().retained_gc_closing_for_test();
        let reached = match phase.as_str() {
            "mark" if parallel => {
                report.durable_batches > 0
                    && report.transactions_allowed
                    && (1..4).contains(&report.marked_objects)
            }
            "mark" => batches > 0 && report.transactions_allowed,
            "completed" => {
                !closing
                    && !sealed
                    && store
                        .transaction_state()
                        .committed_gc_progress_for_test()
                        .is_some_and(|(phase, _, _)| {
                            phase == crate::runtime::transaction::durable_gc::GcPhase::Complete
                        })
            }
            "closing" => closing,
            "sealed" => sealed,
            _ => bail!("unknown child phase"),
        };
        if reached {
            // No Store destructor or orderly storage teardown.
            std::process::exit(73);
        }
        if parallel {
            std::thread::yield_now();
        }
    }
    bail!("crash target never reached")
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn interleaved_gc_repeated_crash_rebuilds_e_and_preserves_floating_e_survivor() -> Result<()> {
    crash_recovery("mark", 3)
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn interleaved_gc_crash_before_final_seal_rebuilds_union() -> Result<()> {
    crash_recovery("closing", 1)
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn interleaved_gc_crash_after_final_seal_preserves_latest_values() -> Result<()> {
    crash_recovery("sealed", 1)
}

#[test]
#[cfg(feature = "transaction-gc-parallel")]
fn parallel_gc_recovers_partial_import_and_both_sides_of_final_seal() -> Result<()> {
    for (phase, rounds) in [("mark", 2), ("completed", 1), ("closing", 1), ("sealed", 1)] {
        crash_recovery_for(
            phase,
            rounds,
            TransactionPersistentCollector::ParallelSnapshot,
        )?;
    }
    Ok(())
}

fn crash_recovery(phase: &str, rounds: u32) -> Result<()> {
    crash_recovery_for(phase, rounds, TransactionPersistentCollector::default())
}

fn crash_recovery_for(
    phase: &str,
    rounds: u32,
    collector: TransactionPersistentCollector,
) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut open = file_profile(directory.path(), TransactionStorageMode::Open);
    open.persistent_collector = collector;
    let (engine, module) = engine()?;
    {
        let mut store = Store::new(&engine, ());
        let mut create = file_profile(
            directory.path(),
            TransactionStorageMode::Create { log_blocks: 256 },
        );
        create.persistent_collector = collector;
        store.configure_transaction_components(&module, &create)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 4096)?;
        assert_eq!(all_versions(&store)?.len(), 4);
    }
    for round in 0..rounds {
        crash_round(directory.path(), round, phase, collector)?;
    }
    if phase == "mark" {
        // The selected PGC manifest has a durable subset. A same-Wasm
        // sidecar from the other policy must never reinterpret those marks.
        reject_swapped_collector_sidecar(&module, directory.path(), &open)?;
    }
    let mut store = Store::new(&engine, ());
    reject_incompatible_gc_format(&mut store, &module, directory.path(), &open)?;
    store.configure_transaction_components(&module, &open)?;
    if phase != "sealed" {
        // Current roots no longer reach X, while E still contains it. It must
        // be loaded from the retained inventory before final control capture.
        assert_eq!(store.transaction_object_table().live_count(), 3);
        assert_eq!(all_versions(&store)?.len(), 4);
    }
    // Under in-place logging (Undo/Redo) recovery abandons an unfinished
    // interleaved mark and recaptures E (`recover_paged_gc_from`): the crashed
    // process's E versions lived in its RAM home version store. The fresh E no
    // longer holds X. A complete mark ("completed", "closing") resumes and
    // keeps X as a floating survivor, as under Zero.
    let in_place =
        crate::runtime::transaction::TransactionLoggingScheme::compiled().in_place_objects();
    let e_holds_x = phase != "sealed" && !(in_place && phase == "mark");
    let mut config = increments();
    config.max_slices = None;
    let final_cycle = store.transaction_persistent_gc(config)?;
    assert!(final_cycle.complete);
    if phase != "sealed" {
        assert_eq!(
            final_cycle.marked_objects,
            if e_holds_x { 4 } else { 3 },
            "F marks differ from the recovered E"
        );
    }
    if e_holds_x {
        assert_eq!(
            all_versions(&store)?.len(),
            4,
            "E-only descendant lost at F"
        );
    }
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(result(&mut store, &instance, "value")?, 499 + rounds as i32);
    assert_eq!(result(&mut store, &instance, "alias")?, 1);
    drop(store);
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(&module, &open)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(result(&mut store, &instance, "value")?, 499 + rounds as i32);
    assert_eq!(result(&mut store, &instance, "alias")?, 1);
    let next_cycle = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    assert!(next_cycle.complete);
    assert_eq!(
        next_cycle.marked_objects, 3,
        "floating survivor retained by next cycle"
    );
    // Zero: the next cycle copies the survivors and its control capture takes
    // the nonobject (root) records into a new control baseline, so X's chunk
    // retires and X leaves the inventory. In-place logging has no control
    // capture (copy certificates cannot cover homes written in place), and X
    // shares its data chunk with the seed transaction's committed pglobal
    // records ($left, $right, $array). Chunk retirement refuses a chunk that
    // holds a committed root record, so X's dead record stays physically
    // present until those globals are rewritten. Its logical collection is
    // the mark check above.
    if !in_place {
        assert_eq!(
            all_versions(&store)?.len(),
            3,
            "floating survivor not collected by next cycle"
        );
    }
    Ok(())
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn interleaved_gc_final_manifest_ack_loss_replays_before_user_admission() -> Result<()> {
    // Allocation and dependency fences can precede the manifest LP. Locate the
    // real committed case from recovery evidence instead of assuming an ordinal.
    for fence in 1..=16 {
        if final_manifest_fence_failure(fence)? {
            return Ok(());
        }
    }
    bail!("no injected fence reached committed F publication")
}

fn final_manifest_fence_failure(fence: usize) -> Result<bool> {
    use crate::runtime::vm::block_region::{
        MappingIoFaultKind, MappingIoFaultTiming, StorageBackingPin, inject_mapping_io_fault,
    };
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine()?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(&module, &memory, &log, 256)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 256)?;
    drive_open(&mut store)?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "set")?
        .call(&mut store, 555)?;
    for _ in 0..100_000 {
        if store
            .transaction_state()
            .retained_gc_final_flush_pending_for_test()
        {
            break;
        }
        ensure!(
            !store.transaction_persistent_gc(increments())?.complete,
            "missed F seal"
        );
    }
    ensure!(
        store
            .transaction_state()
            .retained_gc_final_flush_pending_for_test(),
        "no pending F seal"
    );
    let pin = StorageBackingPin::open_existing(&log)?;
    let fault = inject_mapping_io_fault(
        pin.key().clone(),
        MappingIoFaultKind::FenceData,
        fence,
        MappingIoFaultTiming::After,
    );
    let mut failure = None;
    for _ in 0..4 {
        match store.transaction_persistent_gc(increments()) {
            Ok(report) => ensure!(!report.complete, "faulted seal unexpectedly completed"),
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    let error = failure.context("F publication performed no matching I/O")?;
    ensure!(
        format!("{error:#}").contains("injected actual mapping"),
        "wrong error: {error:#}"
    );
    drop(fault);
    assert!(
        instance
            .get_typed_func::<i32, ()>(&mut store, "set")?
            .call(&mut store, 999)
            .is_err()
    );
    let reader = store.transaction_state().durable_log.gc_page_reader()?;
    let mut final_committed = false;
    store
        .transaction_state()
        .durable_log
        .with_recovered_region_snapshot(&mut |recovered, _| {
            let reference = recovered
                .gc_manifest
                .context("committed manifest missing")?;
            let mut reader = reader.clone();
            let collector = super::super::durable_gc::paged::PagedDurableGc::recover_ref(
                &mut reader,
                reference,
                super::super::durable_gc::paged::PagedGcConfig::default(),
            )?;
            final_committed = collector.context().len() == 340 && collector.context()[253] == 1;
            Ok(())
        })?;
    let mut config = increments();
    config.max_slices = None;
    assert!(store.transaction_persistent_gc(config)?.complete);
    assert_eq!(result(&mut store, &instance, "value")?, 555);
    assert_eq!(result(&mut store, &instance, "alias")?, 1);
    drop(store);
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(result(&mut reopened, &instance, "value")?, 555);
    assert_eq!(result(&mut reopened, &instance, "alias")?, 1);
    Ok(final_committed)
}
