use super::*;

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
                let requested = TransactionBuildComponents {
                    concurrency_control: policy,
                    visibility,
                    addressing,
                };
                assert_eq!(requested.validate().is_ok(), requested == compiled);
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
        assert_eq!(profile.validate().is_ok(), collector.is_available());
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
