//! Tight in-process production-log integration. Every cold reopen follows drop
//! of the Store and restoration of instantiated scratch files from independent shadows.
//! This is a serialized fixed-capacity profile, not a CPU or process simulator.
use crate::prelude::*;
use crate::runtime::vm::block_region::persistence_sim::{Controller, Event, Failure};
use crate::{Config, Engine, Instance, Module, Store, TransactionPersistentGcConfig};

const PROGRAM: &str = r#"(module
  (type $N (tstruct (field (mut i32))))
  (type $A (tarray (mut (tref null $N))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (pglobal $garbage (mut (tref null $A)) (tref.null $A))
  (tfunc (export "seed")
    (local $a (tref null $A)) (local $i i32)
    (tglobal.set $root (tstruct.new $N (i32.const 41)))
    (local.set $a (tarray.new $A (tref.null $N) (i32.const 4096)))
    (loop $fill
      (tarray.set $A (tref.cast_write (local.get $a)) (local.get $i)
        (tstruct.new $N (local.get $i)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $fill (i32.lt_u (local.get $i) (i32.const 4096))))
    (tglobal.set $garbage (local.get $a)))
  (tfunc (export "prune") (tglobal.set $garbage (tref.null $A)))
  (tfunc (export "set")
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (i32.const 42)))
  (tfunc (export "value") (result i32)
    (tstruct.get $N 0 (tref.cast_read (tglobal.get $root)))))"#;

/// `PROGRAM` plus transactional linear memory written in the same
/// transactions. `value` returns -1 unless both granules agree with the
/// object, so the unchanged external oracle (41 or 42) also detects a torn
/// transaction or an object/memory mix after recovery. Seed and update run in
/// separate processes, which is the restart condition of the tmemory undo
/// version bug (docs/shisoft/2026-11-14-logging-phase0-results.md §1).
const PROGRAM_WITH_TMEMORY: &str = r#"(module
  (type $N (tstruct (field (mut i32))))
  (type $A (tarray (mut (tref null $N))))
  (tmemory $m 1 1)
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (pglobal $garbage (mut (tref null $A)) (tref.null $A))
  (tfunc $store_both (param $v i32)
    (i32.tstore $m (i32.const 64) (local.get $v))
    (i32.tstore $m (i32.const 128) (local.get $v)))
  (tfunc (export "seed")
    (local $a (tref null $A)) (local $i i32)
    (tglobal.set $root (tstruct.new $N (i32.const 41)))
    (tcall $store_both (i32.const 41))
    (local.set $a (tarray.new $A (tref.null $N) (i32.const 4096)))
    (loop $fill
      (tarray.set $A (tref.cast_write (local.get $a)) (local.get $i)
        (tstruct.new $N (local.get $i)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $fill (i32.lt_u (local.get $i) (i32.const 4096))))
    (tglobal.set $garbage (local.get $a)))
  (tfunc (export "prune") (tglobal.set $garbage (tref.null $A)))
  (tfunc (export "set")
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (i32.const 42))
    (tcall $store_both (i32.const 42)))
  (tfunc (export "value") (result i32)
    (local $v i32)
    (local.set $v (tstruct.get $N 0 (tref.cast_read (tglobal.get $root))))
    (if (result i32)
      (i32.and
        (i32.eq (i32.tload $m (i32.const 64)) (local.get $v))
        (i32.eq (i32.tload $m (i32.const 128)) (local.get $v)))
      (then (local.get $v))
      (else (i32.const -1)))))"#;
fn module() -> Result<(Engine, Module)> {
    module_for(PROGRAM)
}
fn module_for(program: &str) -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, program)?;
    Ok((engine, module))
}

#[cfg(not(feature = "transaction-gc-parallel"))]
fn exercise(gc: bool, cut: Option<(usize, Failure)>, must_publish: bool) -> Result<usize> {
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 256)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<(), ()>(&mut store, "seed")?
            .call(&mut store, ())?;
        if gc && <crate::runtime::transaction::SelectedGcFormat as crate::runtime::transaction::GcRecordFormat>::GC_MOVING_EPOCH {
            // The moving epoch's first collection bootstraps a control
            // capture before marking. Every cut inside it leaves an unresolved
            // capture preparation, whose registry pin outlives the Store by
            // design: the same process-isolated class as the middle cuts
            // below. Bootstrap here, so the profiled collection is a
            // steady-state cycle whose first and last events this in-process
            // profile can claim, as in nonmoving builds.
            assert!(
                store
                    .transaction_persistent_gc(TransactionPersistentGcConfig::default())?
                    .complete
            );
        }
        instance
            .get_typed_func::<(), ()>(&mut store, "prune")?
            .call(&mut store, ())?;
    }
    // SAFETY: this test exclusively owns these temp files, all Store activity
    // is on this thread, and seed creation/checkpointing has completed.
    // Object-only module does not instantiate a linear tmemory file.
    let shadow_memory = if memory.exists() {
        Some(unsafe { Controller::attach(&memory)? })
    } else {
        None
    };
    let shadow_log = unsafe { Controller::attach(&log)? };
    let files = || -> Result<std::collections::BTreeMap<std::path::PathBuf, u64>> {
        std::fs::read_dir(directory.path())?
            .map(|entry| {
                let entry = entry?;
                Ok((entry.path(), entry.metadata()?.len()))
            })
            .collect()
    };
    let fixed_files = files()?;
    let events;
    let acknowledged;
    {
        // An interrupted commit leaves this thread's current transaction set
        // (MVCC). A real crash would not carry it into the recovering process,
        // and recovery rejects a thread with an active transaction.
        let _clear = super::clear_current_thread_transaction_on_drop_for_test();
        let mut store = Store::new(&engine, ());
        store.open_transaction_storage(&module, &memory, &log)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        if let Some((event, timing)) = cut {
            shadow_log.arm(event, timing);
        } else {
            shadow_log.arm(usize::MAX, Failure::Before);
        }
        let result = if gc {
            store
                .transaction_persistent_gc(TransactionPersistentGcConfig::default())
                .map(|report| {
                    assert!(report.complete);
                    assert!(
                        !report.reclaimed_chunks.is_empty(),
                        "fixture must exercise real retirement"
                    );
                })
        } else {
            instance
                .get_typed_func::<(), ()>(&mut store, "set")?
                .call(&mut store, ())
        };
        events = shadow_log.events();
        let trace = shadow_log.trace();
        assert_eq!(
            files()?,
            fixed_files,
            "profile cannot simulate file creation or growth"
        );
        if cut.is_none() {
            let flushes = trace
                .iter()
                .filter(|e| matches!(e, Event::Flush { .. }))
                .count();
            eprintln!(
                "serialized production profile gc={gc}: {events} events, {flushes} flushes, {} fences",
                events - flushes
            );
            assert!(flushes > 0 && flushes < events);
            assert!(
                matches!(trace.last(), Some(Event::FenceData | Event::FenceAll)),
                "publication baseline must end with a fence"
            );
        }
        // A cut after the commit point (best-effort retirement of undo images,
        // in Undo logging) can still return success: that commit is
        // acknowledged and must recover as committed.
        acknowledged = cut.is_some() && result.is_ok();
        if cut.is_some() && !acknowledged {
            // A cut may preserve an arbitrary subset of outstanding words.
            if shadow_log.pending_words() > 0 {
                shadow_log.drain_word(0)?;
            }
        } else if cut.is_none() {
            result?;
        }
    }
    for _ in 0..2 {
        if let Some(shadow) = &shadow_memory {
            shadow.restore()?;
        }
        shadow_log.restore()?;
        let mut store = Store::new(&engine, ());
        store.open_transaction_storage(&module, &memory, &log)?;
        assert!(
            store
                .transaction_persistent_gc(TransactionPersistentGcConfig::default())?
                .complete
        );
        let instance = Instance::new(&mut store, &module, &[])?;
        let value = instance
            .get_typed_func::<(), i32>(&mut store, "value")?
            .call(&mut store, ())?;
        if gc {
            assert_eq!(value, 41);
        } else if cut.is_none() || must_publish || acknowledged {
            assert_eq!(value, 42);
        } else {
            assert!([41, 42].contains(&value), "torn committed value: {value}");
        }
    }
    Ok(events)
}

/// Native guest entry point: no persistence_sim registration or fault injection.
/// QEMU/host owns persistence and cuts. CXL_GUEST_BACKEND explicitly selects the
/// public CxlPmem, OptanePmem, or FileBacked configuration. Native policies must
/// pass their actual fsdax/topology checks; no file-backed fallback is allowed.
///
/// Required: CXL_GUEST_STORE_DIR, CXL_GUEST_ACTION=seed|update|read|gc.
/// Optional: CXL_GUEST_TMEMORY=1 adds transactional linear memory to every
/// transaction (file backend only; checked native storage rejects tmemory).
/// Optional: CXL_GUEST_BACKEND=cxl|optane|file (defaults to cxl when its feature is
/// compiled, otherwise file). CXL_GUEST_HOLD=1 keeps the Store alive after ACK until host kill;
/// absent or 0 returns normally. WASMTIME_STORAGE_FIXTURE_WAIT_FOR_GO=1 pauses
/// after backend readiness and before workload mutation for external fault setup.
/// An absent storage directory env is a safe no-op.
#[test]
#[ignore = "explicit native guest fixture; requires CXL_GUEST_STORE_DIR and CXL_GUEST_ACTION"]
fn cxl_native_guest_fixture() -> Result<()> {
    use std::io::Write;
    let Some(directory) = std::env::var_os("CXL_GUEST_STORE_DIR") else {
        eprintln!("SKIP cxl_native_guest_fixture: CXL_GUEST_STORE_DIR is unset");
        return Ok(());
    };
    let directory = std::path::PathBuf::from(directory);
    ensure!(
        directory.is_absolute(),
        "CXL_GUEST_STORE_DIR must be absolute"
    );
    let action = std::env::var("CXL_GUEST_ACTION").context("CXL_GUEST_ACTION is required")?;
    ensure!(
        ["seed", "update", "read", "gc"].contains(&action.as_str()),
        "unknown CXL_GUEST_ACTION {action}"
    );
    let hold = match std::env::var("CXL_GUEST_HOLD") {
        Err(std::env::VarError::NotPresent) => false,
        Ok(value) if value == "0" => false,
        Ok(value) if value == "1" => true,
        _ => bail!("CXL_GUEST_HOLD must be absent, 0, or 1"),
    };
    let wait_for_go = match std::env::var("WASMTIME_STORAGE_FIXTURE_WAIT_FOR_GO") {
        Err(std::env::VarError::NotPresent) => false,
        Ok(value) if value == "0" => false,
        Ok(value) if value == "1" => true,
        _ => bail!("WASMTIME_STORAGE_FIXTURE_WAIT_FOR_GO must be absent, 0, or 1"),
    };
    if action == "seed" {
        std::fs::create_dir_all(&directory)?;
    }
    let memory = directory.join("memory");
    let log = directory.join("log");
    let with_tmemory = match std::env::var("CXL_GUEST_TMEMORY") {
        Err(std::env::VarError::NotPresent) => false,
        Ok(value) if value == "0" => false,
        Ok(value) if value == "1" => true,
        _ => bail!("CXL_GUEST_TMEMORY must be absent, 0, or 1"),
    };
    let (engine, module) = if with_tmemory {
        module_for(PROGRAM_WITH_TMEMORY)?
    } else {
        module()?
    };
    println!("GUEST_PROGRAM tmemory={with_tmemory}");
    let mut store = Store::new(&engine, ());
    use super::persist::{DurableLogCleanupBackend, DurableLogCleanupIdentity};
    use super::storage::PersistentStorageBackend;
    use crate::{TransactionComponentConfig, TransactionStorageConfig, TransactionStorageMode};
    let backend = std::env::var("CXL_GUEST_BACKEND").unwrap_or_else(|_| {
        if cfg!(feature = "transaction-storage-cxl") {
            "cxl"
        } else {
            "file"
        }
        .to_owned()
    });
    let log_blocks = match std::env::var("CXL_GUEST_LOG_BLOCKS") {
        Ok(value) => value
            .parse::<u32>()
            .context("CXL_GUEST_LOG_BLOCKS must be u32")?,
        Err(std::env::VarError::NotPresent) => {
            if backend == "file" {
                256
            } else {
                64
            }
        }
        Err(error) => bail!("CXL_GUEST_LOG_BLOCKS: {error}"),
    };
    ensure!(log_blocks > 0, "native guest log capacity must be nonzero");
    println!("GUEST_STORAGE_REQUEST backend={backend} log_blocks={log_blocks}");
    let mode = if action == "seed" {
        TransactionStorageMode::Create { log_blocks }
    } else {
        TransactionStorageMode::Open
    };
    let (storage, expected) = match backend.as_str() {
        "cxl" => (
            TransactionStorageConfig::CxlPmem {
                memory_path: memory,
                log_path: log,
                mode,
            },
            PersistentStorageBackend::CxlPmem,
        ),
        "optane" => (
            TransactionStorageConfig::OptanePmem {
                memory_path: memory,
                log_path: log,
                mode,
            },
            PersistentStorageBackend::OptanePmem,
        ),
        "file" => (
            TransactionStorageConfig::FileBacked {
                memory_path: memory,
                log_path: log,
                mode,
            },
            PersistentStorageBackend::FileBacked,
        ),
        _ => bail!("CXL_GUEST_BACKEND must be cxl, optane, or file"),
    };
    store.configure_transaction_components(&module, &TransactionComponentConfig::new(storage))?;
    let state = store.transaction_state();
    let runtime = state
        .shared_region_runtime_for_publication()
        .context("native fixture has no shared transaction runtime")?;
    let shared = runtime
        .shared_file_backed_storage()?
        .context("native fixture has no persistent storage configuration")?;
    ensure!(
        shared.storage_backend() == expected,
        "selected backend did not reach shared storage"
    );
    let cleanup = state.durable_log.cleanup_identity();
    let cleanup_label = match backend.as_str() {
        "cxl" => {
            ensure!(
                matches!(
                    cleanup,
                    DurableLogCleanupIdentity::Reopenable {
                        backend: DurableLogCleanupBackend::CxlPmem,
                        ..
                    }
                ),
                "CXL fixture did not install native CXL cleanup identity: {cleanup:?}"
            );
            "ReopenableCxlPmem"
        }
        "optane" => {
            ensure!(
                matches!(
                    cleanup,
                    DurableLogCleanupIdentity::Reopenable {
                        backend: DurableLogCleanupBackend::DaxPmem,
                        ..
                    }
                ),
                "Optane fixture did not install native DAX cleanup identity: {cleanup:?}"
            );
            "ReopenableDaxPmem"
        }
        _ => {
            ensure!(
                matches!(cleanup, DurableLogCleanupIdentity::SharedFileBacked(_)),
                "file fixture did not install file-backed cleanup identity: {cleanup:?}"
            );
            "FileBacked"
        }
    };
    if backend != "file" {
        let canonical_log = std::fs::canonicalize(directory.join("log"))?;
        let canonical_log = canonical_log
            .to_str()
            .context("native log path must be UTF-8")?;
        let smaps = std::fs::read_to_string("/proc/self/smaps")
            .context("read actual native fixture VMAs")?;
        let mut matching = false;
        let mut mapping = String::new();
        let mut count = 0;
        for line in smaps.lines() {
            let fields: Vec<_> = line.split_whitespace().collect();
            let header = fields
                .first()
                .and_then(|field| field.split_once('-'))
                .is_some_and(|(start, end)| {
                    !start.is_empty()
                        && !end.is_empty()
                        && start.bytes().all(|b| b.is_ascii_hexdigit())
                        && end.bytes().all(|b| b.is_ascii_hexdigit())
                });
            if header {
                matching = fields.len() >= 6
                    && fields[1].starts_with("rw")
                    && fields[5..].join(" ") == canonical_log;
                mapping = line.to_owned();
            } else if matching && line.starts_with("VmFlags:") {
                ensure!(
                    fields.contains(&"sf") && fields.contains(&"sh"),
                    "actual native log VMA lacks VM_SYNC/shared: {mapping}; {line}"
                );
                count += 1;
                println!("NATIVE_LOG_VMA path={canonical_log} mapping={mapping} flags={line}");
                matching = false;
            }
        }
        ensure!(
            count > 0,
            "no writable actual native log VMA found in self smaps"
        );
        println!("NATIVE_MAP_SYNC_VERIFIED backend={backend} mappings={count}");
    }
    println!("BACKEND_VERIFIED backend={backend} cleanup={cleanup_label}");
    println!("READY action={action} backend={backend}");
    std::io::stdout().flush()?;
    if wait_for_go {
        println!("STORAGE_FIXTURE_WAITING_FOR_GO");
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        ensure!(line == "GO\n", "expected storage fixture GO command");
        println!("STORAGE_FIXTURE_WORKLOAD_START");
        std::io::stdout().flush()?;
    }
    // GC can resume an interrupted cycle before Instance creation is admitted.
    if action == "gc" {
        let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
        ensure!(report.complete, "native guest GC did not complete");
        println!(
            "GC complete=true reclaimed_chunks={}",
            report.reclaimed_chunks.len()
        );
    }
    let instance = Instance::new(&mut store, &module, &[])?;
    if action == "seed" {
        instance
            .get_typed_func::<(), ()>(&mut store, "seed")?
            .call(&mut store, ())?;
        instance
            .get_typed_func::<(), ()>(&mut store, "prune")?
            .call(&mut store, ())?;
    } else if action == "update" {
        instance
            .get_typed_func::<(), ()>(&mut store, "set")?
            .call(&mut store, ())?;
    }
    let value = instance
        .get_typed_func::<(), i32>(&mut store, "value")?
        .call(&mut store, ())?;
    if action == "seed" {
        ensure!(value == 41, "seed value mismatch: {value}");
    }
    if action == "update" {
        ensure!(value == 42, "updated value mismatch: {value}");
    }
    println!("ACK action={action} value={value}");
    std::io::stdout().flush()?;
    if hold {
        // Keep mappings/Store live for an explicitly requested external kill.
        loop {
            std::thread::park_timeout(std::time::Duration::from_secs(1));
        }
    }
    Ok(())
}

#[cfg(not(feature = "transaction-gc-parallel"))]
mod non_parallel_gc {
    use super::*;

    #[test]
    fn cxl_failure_production_commit_cold_recovery() -> Result<()> {
        let events = exercise(false, None, false)?;
        assert!(events >= 2);
        for event in 1..=events {
            for timing in [Failure::Before, Failure::After] {
                exercise(
                    false,
                    Some((event, timing)),
                    event == events && matches!(timing, Failure::After),
                )
                .with_context(|| {
                    format!("commit cut event={event} timing={timing:?} of {events}")
                })?;
            }
        }
        Ok(())
    }

    #[cfg_attr(
        any(
            feature = "transaction-logging-undo",
            feature = "transaction-logging-redo"
        ),
        ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
    )]
    #[test]
    fn cxl_failure_production_gc_retirement_cold_recovery() -> Result<()> {
        let events = exercise(true, None, false)?;
        assert!(events >= 2);
        // Middle GC cuts may retain process-global mapping pins after Store drop;
        // restore correctly rejects those live aliases. They require process
        // isolation and are deliberately not claimed by this in-process profile.
        // Deliberately bounded first integration; most intermediate events remain
        // uncovered here. Successful baseline must retire actual production chunks.
        for event in [1, 2, events.saturating_sub(1), events] {
            for timing in [Failure::Before, Failure::After] {
                exercise(true, Some((event, timing)), false).with_context(|| {
                    format!("GC cut event={event} timing={timing:?} of {events}")
                })?;
            }
        }
        Ok(())
    }

    #[test]
    fn cxl_failure_commit_previous_event19_reproducer() -> Result<()> {
        exercise(false, Some((19, Failure::After)), false)?;
        Ok(())
    }
}
