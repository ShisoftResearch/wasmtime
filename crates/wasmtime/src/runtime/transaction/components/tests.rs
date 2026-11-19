use super::*;

// Identity constants (audit A3): each trait constant equals the cfg expression
// it replaced, in every build.
mod identity_pins {
    use crate::runtime::transaction::{
        Addressing, ConcurrencyControl as Cc, SelectedAddressing, TransactionAddressingMode,
        TransactionVisibilityMode, concurrency::SELECTED_POLICY_WAITS,
        visibility::{SelectedTransactionVisibility, TransactionVisibility},
    };

    const CC: Cc = Cc::default_for_build();
    const _: () = assert!(
        matches!(CC, Cc::TimestampOrdering) == cfg!(feature = "transaction-cc-timestamp-ordering")
    );
    const _: () = assert!(
        matches!(CC, Cc::OptimisticValidation)
            == cfg!(feature = "transaction-cc-optimistic-validation")
    );
    const _: () = assert!(matches!(CC, Cc::WaitDie) == cfg!(feature = "transaction-cc-wait-die"));
    const _: () =
        assert!(matches!(CC, Cc::WoundWait) == cfg!(feature = "transaction-cc-wound-wait"));
    const _: () =
        assert!(matches!(CC, Cc::StrictTwoPhaseLocking) == cfg!(feature = "transaction-cc-strict-2pl"));
    const _: () =
        assert!(matches!(CC, Cc::NoWaitAbort) == cfg!(feature = "transaction-cc-nowait-abort"));
    const _: () = assert!(
        matches!(CC, Cc::LockBased)
            == cfg!(not(any(
                feature = "transaction-cc-wait-die",
                feature = "transaction-cc-wound-wait",
                feature = "transaction-cc-strict-2pl",
                feature = "transaction-cc-nowait-abort",
                feature = "transaction-cc-optimistic-validation",
                feature = "transaction-cc-timestamp-ordering"
            )))
    );
    const _: () = assert!(
        SELECTED_POLICY_WAITS
            == cfg!(any(
                feature = "transaction-cc-wait-die",
                feature = "transaction-cc-wound-wait"
            ))
    );
    const _: () = assert!(
        matches!(
            <SelectedTransactionVisibility as TransactionVisibility>::KIND,
            TransactionVisibilityMode::Mvcc
        ) == cfg!(feature = "transaction-mvcc")
    );
    const _: () = assert!(
        <SelectedTransactionVisibility as TransactionVisibility>::MULTIVERSION
            == cfg!(feature = "transaction-mvcc")
    );
    const _: () = assert!(
        matches!(
            <SelectedAddressing as Addressing>::KIND,
            TransactionAddressingMode::PersistentOffset
        ) == cfg!(feature = "transaction-address-offset")
    );
}

#[test]
fn requirements_reject_other_builds_without_silent_substitution() {
    let compiled = TransactionBuildComponents::compiled();
    compiled.validate().unwrap();
    for policy in [
        ConcurrencyControl::LockBased,
        ConcurrencyControl::NoWaitAbort,
        ConcurrencyControl::StrictTwoPhaseLocking,
        ConcurrencyControl::WoundWait,
        ConcurrencyControl::WaitDie,
        ConcurrencyControl::OptimisticValidation,
        ConcurrencyControl::TimestampOrdering,
    ] {
        for visibility in [
            TransactionVisibilityMode::SingleVersion,
            TransactionVisibilityMode::Mvcc,
        ] {
            for addressing in [
                TransactionAddressingMode::ObjectTable,
                TransactionAddressingMode::PersistentOffset,
            ] {
                for logging in [
                    TransactionLoggingScheme::Zero,
                    TransactionLoggingScheme::Undo,
                    TransactionLoggingScheme::Redo,
                ] {
                    let requested = TransactionBuildComponents {
                        concurrency_control: policy,
                        visibility,
                        addressing,
                        logging,
                    };
                    assert_eq!(requested.validate().is_ok(), requested == compiled);
                }
            }
        }
    }
}

#[test]
fn file_storage_requires_a_compiled_compatible_collector() {
    for collector in [
        TransactionPersistentCollector::Reference,
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ] {
        let mut profile = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
            memory_path: "memory".into(),
            log_path: "log".into(),
            mode: TransactionStorageMode::Create { log_blocks: 1 },
        });
        profile.persistent_collector = collector;
        let supported_by_logging = TransactionLoggingScheme::compiled()
            .validate_components(TransactionBuildComponents::compiled(), Some(collector))
            .is_ok();
        assert_eq!(
            profile.validate().is_ok(),
            collector.is_available() && supported_by_logging
        );
    }
    let default = TransactionPersistentCollector::default();
    assert_eq!(
        default.is_available(),
        cfg!(any(
            feature = "transaction-gc-retained",
            feature = "transaction-gc-parallel",
            feature = "transaction-gc-reference"
        ))
    );
}

#[test]
fn volatile_storage_does_not_claim_durable_maintenance() {
    let mut config = TransactionComponentConfig::new(TransactionStorageConfig::Volatile);
    config.validate().unwrap();
    config.automatic_gc = Some(TransactionPersistentGcSchedule::default());
    assert!(config.validate().is_err());
}

#[cfg(all(feature = "cranelift", feature = "wat", unix))]
mod embedding {
    use super::*;
    use crate::{Config, Engine, Instance, Module, Store, TransactionPersistentGcConfig};

    const APP: &str = r#"(module
      (type $Node (tstruct (field (mut i32))))
      (pglobal $root (mut (tref null $Node)) (tref.null $Node))
      (tfunc (export "set") (param i32)
        (tglobal.set $root (tstruct.new $Node (local.get 0))))
      (tfunc (export "get") (result i32)
        (tstruct.get $Node 0 (tref.cast_read (tglobal.get $root)))))"#;

    fn app() -> Result<(Engine, Module)> {
        let mut config = Config::new();
        config.wasm_gc(true).retain_wasm_bytecode(true);
        let engine = Engine::new(&config)?;
        let module = Module::new(&engine, APP)?;
        Ok((engine, module))
    }

    fn file_config(
        path: &std::path::Path,
        mode: TransactionStorageMode,
    ) -> TransactionComponentConfig {
        TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
            memory_path: path.join("memory"),
            log_path: path.join("log"),
            mode,
        })
    }

    #[test]
    fn incompatible_profiles_fail_before_files_and_leave_store_retryable() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (engine, module) = app()?;
        let mut store = Store::new(&engine, ());
        let good = file_config(
            dir.path(),
            TransactionStorageMode::Create { log_blocks: 64 },
        );
        let mut bad_build = good.clone();
        bad_build.build.visibility = match good.build.visibility {
            TransactionVisibilityMode::SingleVersion => TransactionVisibilityMode::Mvcc,
            TransactionVisibilityMode::Mvcc => TransactionVisibilityMode::SingleVersion,
        };
        assert!(
            store
                .configure_transaction_components(&module, &bad_build)
                .is_err()
        );
        let mut bad_schedule = good.clone();
        bad_schedule.automatic_gc = Some(TransactionPersistentGcSchedule {
            pressure_check_calls: 0,
            ..Default::default()
        });
        assert!(
            store
                .configure_transaction_components(&module, &bad_schedule)
                .is_err()
        );
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 0);
        store.configure_transaction_components(&module, &good)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "set")?
            .call(&mut store, 17)?;
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "get")?
                .call(&mut store, ())?,
            17
        );
        Ok(())
    }

    #[test]
    fn configured_file_store_reopens_and_collects_with_same_values() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (engine, module) = app()?;
        {
            let mut store = Store::new(&engine, ());
            let create = file_config(
                dir.path(),
                TransactionStorageMode::Create { log_blocks: 64 },
            );
            store.configure_transaction_components(&module, &create)?;
            let instance = Instance::new(&mut store, &module, &[])?;
            instance
                .get_typed_func::<i32, ()>(&mut store, "set")?
                .call(&mut store, 42)?;
            let report =
                store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
            assert!(report.complete);
        }
        let mut store = Store::new(&engine, ());
        let mut open = file_config(dir.path(), TransactionStorageMode::Open);
        open.automatic_gc = Some(TransactionPersistentGcSchedule::default());
        store.configure_transaction_components(&module, &open)?;
        assert!(store.transaction_persistent_gc_status().enabled);
        let instance = Instance::new(&mut store, &module, &[])?;
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "get")?
                .call(&mut store, ())?,
            42
        );
        assert!(
            store
                .configure_transaction_components(&module, &open)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn volatile_profile_keeps_normal_module_support_and_rejects_late_setup() -> Result<()> {
        let engine = Engine::default();
        // Volatile modules do not require retained bytes or persistent-root types.
        let module = Module::new(
            &engine,
            "(module (func (export \"value\") (result i32) i32.const 9))",
        )?;
        let mut store = Store::new(&engine, ());
        let profile = TransactionComponentConfig::new(TransactionStorageConfig::Volatile);
        store.configure_transaction_components(&module, &profile)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "value")?
                .call(&mut store, ())?,
            9
        );
        assert!(
            store
                .configure_transaction_components(&module, &profile)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn open_never_creates_and_zero_capacity_never_writes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (engine, module) = app()?;
        let mut store = Store::new(&engine, ());
        for mode in [
            TransactionStorageMode::Open,
            TransactionStorageMode::Create { log_blocks: 0 },
        ] {
            let profile = file_config(dir.path(), mode);
            assert!(
                store
                    .configure_transaction_components(&module, &profile)
                    .is_err()
            );
            assert_eq!(std::fs::read_dir(dir.path())?.count(), 0);
        }
        Ok(())
    }

    #[test]
    fn retained_graph_interleaving_matches_selected_addressing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (engine, module) = app()?;
        let mut store = Store::new(&engine, ());
        let mut profile = file_config(
            dir.path(),
            TransactionStorageMode::Create { log_blocks: 64 },
        );
        let mut schedule = TransactionPersistentGcSchedule::default();
        schedule.gc.interleave_transactions = true;
        profile.automatic_gc = Some(schedule);
        if profile.persistent_collector.supports_interleaved_marking() {
            store.configure_transaction_components(&module, &profile)?;
            assert!(store.transaction_persistent_gc_status().enabled);
        } else {
            assert!(
                store
                    .configure_transaction_components(&module, &profile)
                    .is_err()
            );
        }
        Ok(())
    }
}

#[test]
fn native_storage_features_fail_explicitly_without_substitution() {
    use crate::runtime::transaction::storage::PersistentStorageBackend as Backend;
    for (backend, available, feature) in [
        (
            Backend::OptanePmem,
            cfg!(all(
                feature = "transaction-storage-optane",
                target_os = "linux"
            )),
            "transaction-storage-optane",
        ),
        (
            Backend::CxlPmem,
            cfg!(all(
                feature = "transaction-storage-cxl",
                target_os = "linux"
            )),
            "transaction-storage-cxl",
        ),
    ] {
        if !available {
            let error = backend.validate_available().unwrap_err().to_string();
            assert!(
                error.contains(feature) || error.contains("Linux"),
                "{error}"
            );
            let storage = match backend {
                Backend::OptanePmem => TransactionStorageConfig::OptanePmem {
                    memory_path: "memory".into(),
                    log_path: "log".into(),
                    mode: TransactionStorageMode::Open,
                },
                Backend::CxlPmem => TransactionStorageConfig::CxlPmem {
                    memory_path: "memory".into(),
                    log_path: "log".into(),
                    mode: TransactionStorageMode::Open,
                },
                _ => unreachable!(),
            };
            assert!(
                TransactionComponentConfig::new(storage)
                    .validate()
                    .unwrap_err()
                    .to_string()
                    .contains(feature)
                    || !cfg!(target_os = "linux")
            );
        }
    }
}

#[test]
fn shared_native_configuration_retains_backend_and_cohort_locks() -> Result<()> {
    use crate::runtime::transaction::storage::PersistentStorageBackend as Backend;
    use crate::runtime::transaction::{TMemoryBackend, TransactionRegionRuntime};
    for backend in [Backend::OptanePmem, Backend::CxlPmem] {
        if backend.validate_available().is_err() {
            continue;
        }
        let runtime = TransactionRegionRuntime::default();
        let memory = std::path::Path::new("native-memory");
        let log = std::path::Path::new("native-log");
        runtime.transition_to_created_persistent_storage(backend, memory, log, 32, |shared| {
            assert_eq!(shared.storage_backend(), backend);
            assert_eq!(
                shared.transaction_config()?.tmemory_backend(),
                TMemoryBackend::DaxPmem
            );
            Ok(())
        })?;
        let original = runtime.shared_file_backed_storage()?.unwrap();
        let mut unbound = crate::runtime::transaction::TransactionState::default();
        assert!(
            unbound
                .create_shared_file_backed_durable_log(&original)
                .unwrap_err()
                .to_string()
                .contains("execution runtime")
        );
        assert!(
            unbound
                .open_shared_file_backed_durable_log(&original)
                .unwrap_err()
                .to_string()
                .contains("execution runtime")
        );
        runtime.transition_to_opened_persistent_storage(backend, memory, log, 32, |shared| {
            assert_eq!(shared.storage_backend(), backend);
            assert!(std::sync::Arc::ptr_eq(
                &original.durable_log_allocator_lock(),
                &shared.durable_log_allocator_lock()
            ));
            assert!(std::sync::Arc::ptr_eq(
                &original.tmemory_commit_lock(),
                &shared.tmemory_commit_lock()
            ));
            Ok(())
        })?;
        let adopted = runtime
            .shared_file_backed_storage_for_store_adoption()?
            .unwrap();
        assert_eq!(adopted.storage_backend(), backend);
        assert_eq!(
            adopted.transaction_config()?.tmemory_backend(),
            TMemoryBackend::DaxPmem
        );
        assert!(
            runtime
                .transition_to_opened_persistent_storage(
                    Backend::FileBacked,
                    memory,
                    log,
                    32,
                    |_| -> Result<()> { panic!("wrong backend reached transition") }
                )
                .is_err()
        );
        assert_eq!(
            runtime
                .shared_file_backed_storage()?
                .unwrap()
                .storage_backend(),
            backend
        );
    }
    Ok(())
}

#[cfg(all(feature = "cranelift", feature = "wat", unix))]
mod native_embedding {
    use super::*;
    use crate::runtime::transaction::{
        reopen::CheckedModule, storage::PersistentStorageBackend as Backend,
    };
    use crate::{Config, Engine, Module, Store};

    fn engine() -> Result<Engine> {
        let mut config = Config::new();
        config.wasm_gc(true).retain_wasm_bytecode(true);
        Engine::new(&config)
    }
    fn native_config(backend: Backend, directory: &std::path::Path) -> TransactionComponentConfig {
        let memory_path = directory.join("memory");
        let log_path = directory.join("log");
        let mode = TransactionStorageMode::Create { log_blocks: 32 };
        TransactionComponentConfig::new(match backend {
            Backend::OptanePmem => TransactionStorageConfig::OptanePmem {
                memory_path,
                log_path,
                mode,
            },
            Backend::CxlPmem => TransactionStorageConfig::CxlPmem {
                memory_path,
                log_path,
                mode,
            },
            _ => unreachable!(),
        })
    }
    #[test]
    fn native_linear_module_rejected_before_storage_creation() -> Result<()> {
        let engine = engine()?;
        let module = Module::new(&engine, "(module (tmemory 1))")?;
        for backend in [Backend::OptanePmem, Backend::CxlPmem] {
            if backend.validate_available().is_err() {
                continue;
            }
            let dir = tempfile::tempdir()?;
            let mut store = Store::new(&engine, ());
            let error = store
                .configure_transaction_components(&module, &native_config(backend, dir.path()))
                .unwrap_err();
            assert!(
                error.to_string().contains("transactional linear memory"),
                "{error:#}"
            );
            assert_eq!(std::fs::read_dir(dir.path())?.count(), 0);
        }
        Ok(())
    }
    #[test]
    fn native_ordinary_filesystem_rejection_leaves_setup_retryable() -> Result<()> {
        let engine = engine()?;
        let module = Module::new(&engine, "(module)")?;
        for backend in [Backend::OptanePmem, Backend::CxlPmem] {
            if backend.validate_available().is_err() {
                continue;
            }
            let dir = tempfile::tempdir()?;
            let mut store = Store::new(&engine, ());
            assert!(
                store
                    .configure_transaction_components(&module, &native_config(backend, dir.path()))
                    .is_err()
            );
            assert_eq!(std::fs::read_dir(dir.path())?.count(), 0);
            store.create_transaction_storage(
                &module,
                dir.path().join("memory"),
                dir.path().join("log"),
                32,
            )?;
        }
        Ok(())
    }
    #[test]
    fn manifest_backend_mismatch_rejected_before_log_recovery() -> Result<()> {
        let engine = engine()?;
        let module = Module::new(&engine, "(module)")?;
        for tag in [Backend::OptanePmem.tag(), Backend::CxlPmem.tag()] {
            let dir = tempfile::tempdir()?;
            let log = dir.path().join("log");
            let memory = dir.path().join("memory");
            CheckedModule::new(&engine, &module, TransactionPersistentCollector::default())?
                .create_manifest(&log)?;
            let manifest_path = dir.path().join("log.module");
            let mut manifest = std::fs::read(&manifest_path)?;
            let backend_at = manifest.iter().position(|byte| *byte == 0).unwrap() + 1;
            manifest[backend_at] = tag;
            std::fs::write(&manifest_path, &manifest)?;
            // Malformed bytes would fail native log recovery if reached.
            std::fs::write(&log, [0xa5; 64])?;
            let mut store = Store::new(&engine, ());
            let error = store
                .open_transaction_storage(&module, &memory, &log)
                .unwrap_err();
            assert!(
                error.to_string().contains("storage backend mismatch"),
                "{error:#}"
            );
            assert_eq!(std::fs::read(&log)?, [0xa5; 64]);
            assert_eq!(std::fs::read(&manifest_path)?, manifest);
            std::fs::remove_file(&log)?;
            std::fs::remove_file(&manifest_path)?;
            store.create_transaction_storage(&module, &memory, &log, 32)?;
        }
        Ok(())
    }
}
