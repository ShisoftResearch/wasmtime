use crate::prelude::*;
use crate::{
    Config, Engine, Instance, Module, RootScope, Store, TransactionAnyRef,
    TransactionPersistentGcConfig,
};

const GRAPH: &str = r#"
(module
  (rec
    (type $Node (tstruct (field $value (mut i32)) (field $next (mut (tref null $Node)))))
    (type $Array (tarray (mut (tref null $Node)))))
  (pglobal $root (mut (tref null $Node)) (tref.null $Node))
  (pglobal $array (mut (tref null $Array)) (tref.null $Array))
  (tfunc (export "seed") (param $value i32)
    (local $first (tref null $Node)) (local $second (tref null $Node))
    (local.set $first (tstruct.new $Node (local.get $value) (tref.null $Node)))
    (local.set $second (tstruct.new $Node (i32.const 7) (local.get $first)))
    (tstruct.set $Node $next (tref.cast_write (local.get $first)) (local.get $second))
    (tglobal.set $root (local.get $first))
    (tglobal.set $array (tarray.new $Array (local.get $first) (i32.const 128))))
  (tfunc (export "value") (result i32)
    (tstruct.get $Node $value (tref.cast_read (tglobal.get $root))))
  (tfunc (export "alias") (result i32)
    (tref.eq (tglobal.get $root)
      (tarray.get $Array (tref.cast_read (tglobal.get $array)) (i32.const 127))))
  (tfunc (export "get") (result (tref null $Node)) (tglobal.get $root))
  (tfunc (export "read") (param (tref null $Node)) (result i32)
    (tstruct.get $Node $value (tref.cast_read (local.get 0))))
  (tfunc (export "set") (param i32)
    (tstruct.set $Node $value (tref.cast_write (tglobal.get $root)) (local.get 0)))
  (tfunc (export "clear")
    (tglobal.set $root (tref.null $Node))
    (tglobal.set $array (tref.null $Array))))
"#;

fn engine_and_module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GRAPH)?;
    Ok((engine, module))
}

fn small_slices(max_slices: Option<u64>) -> TransactionPersistentGcConfig {
    TransactionPersistentGcConfig {
        slice_bytes: 256,
        slice_work: 1,
        slices_per_batch: 8,
        max_slices,
        ..Default::default()
    }
}

#[test]
fn durable_gc_public_reuses_unchanged_directory_pages() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_and_module()?;
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 256)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 42)?;
        let first = store.transaction_persistent_gc(small_slices(None))?;
        assert!(first.complete && first.directory_pages_written > 0);
        assert_eq!(
            first.copied_objects, 0,
            "fixture must have stable physical sources"
        );
        let unchanged = store.transaction_persistent_gc(small_slices(None))?;
        assert!(unchanged.complete);
        assert_eq!(
            unchanged.directory_pages_written, 0,
            "unchanged directory was rewritten: {unchanged:?}"
        );
        assert_eq!(unchanged.directory_payload_bytes, 0);
        assert!(unchanged.directory_pages_reused > 0);
        instance
            .get_typed_func::<i32, ()>(&mut store, "set")?
            .call(&mut store, 99)?;
        let changed = store.transaction_persistent_gc(small_slices(None))?;
        assert!(changed.complete);
        assert!(
            (1..=16).contains(&changed.directory_pages_written),
            "one leaf update exceeded its fixed radix path: {changed:?}"
        );
        assert!(
            changed.directory_payload_bytes <= 4 * 1024,
            "small update has excessive directory write amplification: {changed:?}"
        );
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "value")?
                .call(&mut store, ())?,
            99
        );
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "alias")?
                .call(&mut store, ())?,
            1
        );
    }
    let mut store = Store::new(&engine, ());
    store.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "value")?
            .call(&mut store, ())?,
        99
    );
    let unchanged = store.transaction_persistent_gc(small_slices(None))?;
    assert!(unchanged.complete);
    assert_eq!(
        unchanged.directory_pages_written, 0,
        "reopening lost page sharing"
    );
    assert_eq!(unchanged.directory_payload_bytes, 0);
    Ok(())
}

#[test]
fn durable_gc_public_batches_slices_and_blocks_mutation_until_complete() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_and_module()?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(&module, &memory, &log, 256)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 42)?;
    // Preparation now consumes slices too. Leave enough for a published batch,
    // while the 128-element array still guarantees unfinished tracing.
    let initial = store.transaction_persistent_gc(small_slices(Some(64)))?;
    assert!(!initial.complete);
    assert!(initial.durable_batches > 0);
    assert!(initial.durable_batches < initial.slices);
    assert!(
        instance
            .get_typed_func::<i32, ()>(&mut store, "set")?
            .call(&mut store, 99)
            .is_err()
    );
    let completed = store.transaction_persistent_gc(small_slices(None))?;
    assert!(completed.complete);
    assert_eq!(initial.epoch, completed.epoch);
    assert!(completed.marked_objects >= 3);
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "value")?
            .call(&mut store, ())?,
        42
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "alias")?
            .call(&mut store, ())?,
        1
    );
    instance
        .get_typed_func::<i32, ()>(&mut store, "set")?
        .call(&mut store, 43)?;
    Ok(())
}

#[test]
fn durable_gc_public_resumes_partial_array_after_reopen() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_and_module()?;
    let epoch;
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 256)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 71)?;
        let progress = store.transaction_persistent_gc(small_slices(Some(32)))?;
        assert!(!progress.complete);
        epoch = progress.epoch;
    }
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    assert!(Instance::new(&mut reopened, &module, &[]).is_err());
    let progress = reopened.transaction_persistent_gc(TransactionPersistentGcConfig {
        slices_per_batch: 1,
        ..small_slices(None)
    })?;
    assert!(progress.complete);
    assert_eq!(progress.epoch, epoch);
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut reopened, "value")?
            .call(&mut reopened, ())?,
        71
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut reopened, "alias")?
            .call(&mut reopened, ())?,
        1
    );
    Ok(())
}

#[test]
fn durable_gc_public_completed_checkpoint_preserves_later_publications() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_and_module()?;
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 256)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 1)?;
        assert!(
            store
                .transaction_persistent_gc(small_slices(None))?
                .complete
        );
        instance
            .get_typed_func::<(), ()>(&mut store, "clear")?
            .call(&mut store, ())?;
        assert!(
            store
                .transaction_persistent_gc(small_slices(None))?
                .complete
        );
        assert!(
            store
                .transaction_object_table()
                .persistent_object_ids()?
                .is_empty()
        );
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 88)?;
    }
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut reopened, "value")?
            .call(&mut reopened, ())?,
        88
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut reopened, "alias")?
            .call(&mut reopened, ())?,
        1
    );
    assert!(
        reopened
            .transaction_persistent_gc(small_slices(None))?
            .complete
    );
    Ok(())
}

#[test]
fn durable_gc_public_empty_directory_reopen_preserves_allocation_frontier() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_and_module()?;
    let previous_max;
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 256)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 42)?;
        previous_max = *store
            .transaction_object_table()
            .persistent_object_ids()?
            .last()
            .context("seed must publish objects")?;
        // Install a nonempty authoritative base first. The next collection
        // must replace it before retiring sources for the now-dead objects.
        assert!(
            store
                .transaction_persistent_gc(small_slices(None))?
                .complete
        );
        instance
            .get_typed_func::<(), ()>(&mut store, "clear")?
            .call(&mut store, ())?;
        assert!(
            store
                .transaction_persistent_gc(small_slices(None))?
                .complete
        );
        assert!(
            store
                .transaction_object_table()
                .persistent_object_ids()?
                .is_empty()
        );
    }
    {
        let mut store = Store::new(&engine, ());
        store.open_transaction_storage(&module, &memory, &log)?;
        let before_instance = store.transaction_object_table().persistent_object_ids()?;
        let instance = Instance::new(&mut store, &module, &[])?;
        let after_instance = store.transaction_object_table().persistent_object_ids()?;
        assert!(
            after_instance.is_empty(),
            "empty checkpoint restored objects: before instance {before_instance:?}; after {after_instance:?}"
        );
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 99)?;
        let ids = store.transaction_object_table().persistent_object_ids()?;
        assert!(!ids.is_empty());
        assert!(ids.iter().all(|id| *id > previous_max));
        assert!(
            store
                .transaction_persistent_gc(small_slices(None))?
                .complete
        );
    }
    let mut store = Store::new(&engine, ());
    store.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "value")?
            .call(&mut store, ())?,
        99
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "alias")?
            .call(&mut store, ())?,
        1
    );
    Ok(())
}

#[test]
fn durable_gc_public_directory_lost_ack_replays_before_allowing_mutation() -> Result<()> {
    exercise_directory_checkpoint_retry(false)
}

#[test]
fn durable_gc_public_directory_retries_partial_rebase_drain() -> Result<()> {
    exercise_directory_checkpoint_retry(true)
}

fn exercise_directory_checkpoint_retry(after_drain: bool) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_and_module()?;
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 256)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 23)?;
        {
            let _ack_fault =
                (!after_drain).then(super::TxDurableLog::fail_after_next_directory_commit_for_test);
            let _drain_fault =
                after_drain.then(super::TransactionState::fail_after_next_directory_drain_for_test);
            let error = store
                .transaction_persistent_gc(small_slices(None))
                .expect_err("directory publication fault must fire");
            assert!(format!("{error:#}").contains("injected"), "{error:#}");
        }
        assert!(
            instance
                .get_typed_func::<i32, ()>(&mut store, "set")?
                .call(&mut store, 24)
                .is_err()
        );
        if after_drain {
            let mut complete = false;
            for _ in 0..10000 {
                let progress = store.transaction_persistent_gc(small_slices(Some(4)))?;
                assert!(progress.slices <= 4, "replay exceeded per-call slice limit");
                if progress.complete {
                    complete = true;
                    break;
                }
                assert!(
                    instance
                        .get_typed_func::<i32, ()>(&mut store, "set")?
                        .call(&mut store, 24)
                        .is_err()
                );
            }
            assert!(complete, "directory replay failed to make progress");
        } else {
            assert!(
                store
                    .transaction_persistent_gc(small_slices(None))?
                    .complete
            );
        }
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "value")?
                .call(&mut store, ())?,
            23
        );
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "alias")?
                .call(&mut store, ())?,
            1
        );
        instance
            .get_typed_func::<i32, ()>(&mut store, "set")?
            .call(&mut store, 24)?;
    }
    let mut store = Store::new(&engine, ());
    store.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "value")?
            .call(&mut store, ())?,
        24
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "alias")?
            .call(&mut store, ())?,
        1
    );
    Ok(())
}

#[test]
fn durable_gc_public_failed_directory_publication_preserves_newer_runtime_versions() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_and_module()?;
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 256)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 23)?;
        assert!(
            store
                .transaction_persistent_gc(small_slices(None))?
                .complete
        );
        // Two updates to the same object assign two runtime directory versions.
        // Reconstructing just the final winner from the older checkpoint must
        // not replace that still-valid in-memory version assignment on retry.
        for value in [24, 25] {
            instance
                .get_typed_func::<i32, ()>(&mut store, "set")?
                .call(&mut store, value)?;
        }
        let runtime = store
            .transaction_state()
            .shared_region_runtime
            .clone()
            .unwrap();
        let (_, identity) = runtime
            .next_persistent_root(None)?
            .context("missing root")?;
        let before = runtime
            .persistent_object_directory_entry(identity)?
            .context("missing object")?;
        {
            let _fault = super::TxDurableLog::fail_before_next_directory_commit_for_test();
            let error = store
                .transaction_persistent_gc(small_slices(None))
                .expect_err("publication must fail before committing its replacement");
            assert!(format!("{error:#}").contains("injected"), "{error:#}");
        }
        assert!(
            instance
                .get_typed_func::<i32, ()>(&mut store, "set")?
                .call(&mut store, 26)
                .is_err()
        );
        assert!(
            store
                .transaction_persistent_gc(small_slices(None))?
                .complete
        );
        let after = runtime
            .persistent_object_directory_entry(identity)?
            .context("object lost on retry")?;
        assert_eq!(after.directory_version, before.directory_version);
        assert_eq!(after.record_version, before.record_version);
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "value")?
                .call(&mut store, ())?,
            25
        );
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "alias")?
                .call(&mut store, ())?,
            1
        );
    }
    let mut store = Store::new(&engine, ());
    store.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "value")?
            .call(&mut store, ())?,
        25
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "alias")?
            .call(&mut store, ())?,
        1
    );
    Ok(())
}

#[test]
fn durable_gc_public_retains_detached_host_aliases() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_and_module()?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(&module, &memory, &log, 256)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 91)?;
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
    assert!(
        store
            .transaction_persistent_gc(small_slices(None))?
            .complete
    );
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
            .transaction_persistent_gc(small_slices(None))?
            .complete
    );
    assert!(
        store
            .transaction_object_table()
            .persistent_object_ids()?
            .is_empty()
    );
    Ok(())
}

#[test]
fn durable_gc_public_rejects_invalid_budgets_before_mutation() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_and_module()?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(&module, &memory, &log, 256)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    for config in [
        TransactionPersistentGcConfig {
            slice_bytes: 0,
            ..small_slices(None)
        },
        TransactionPersistentGcConfig {
            slice_work: 0,
            ..small_slices(None)
        },
        TransactionPersistentGcConfig {
            slices_per_batch: 0,
            ..small_slices(None)
        },
        TransactionPersistentGcConfig {
            metadata_cache_bytes: 1,
            ..small_slices(None)
        },
        TransactionPersistentGcConfig {
            metadata_cache_bytes: usize::MAX,
            ..small_slices(None)
        },
        TransactionPersistentGcConfig {
            metadata_work: 0,
            ..small_slices(None)
        },
    ] {
        assert!(store.transaction_persistent_gc(config).is_err());
    }
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 5)?;
    assert!(
        store
            .transaction_persistent_gc(small_slices(None))?
            .complete
    );
    Ok(())
}

#[test]
#[ignore]
fn durable_gc_public_crash_child() -> Result<()> {
    let directory = std::env::var_os("WASMTIME_DURABLE_GC_CRASH_DIR")
        .context("crash child requires a test storage directory")?;
    let directory = std::path::PathBuf::from(directory);
    let (engine, module) = engine_and_module()?;
    let mut store = Store::new(&engine, ());
    store.open_transaction_storage(&module, directory.join("memory"), directory.join("log"))?;
    let progress = store.transaction_persistent_gc(small_slices(Some(16)))?;
    assert!(!progress.complete);
    std::process::exit(73);
}

#[test]
fn durable_gc_public_repeated_process_exit_resumes_committed_batches() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_and_module()?;
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 256)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 101)?;
    }
    for _restart in 0..3 {
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "runtime::transaction::durable_gc_integration_tests::durable_gc_public_crash_child",
                "--ignored",
                "--nocapture",
            ])
            .env("WASMTIME_DURABLE_GC_CRASH_DIR", directory.path())
            .output()?;
        assert_eq!(
            output.status.code(),
            Some(73),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    let progress = reopened.transaction_persistent_gc(small_slices(None))?;
    assert!(progress.complete);
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut reopened, "value")?
            .call(&mut reopened, ())?,
        101
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut reopened, "alias")?
            .call(&mut reopened, ())?,
        1
    );
    Ok(())
}

#[test]
fn durable_gc_public_rejects_shared_region_until_other_store_detaches() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (engine, module) = engine_and_module()?;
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
        .call(&mut store, 9)?;
    let runtime = store
        .transaction_state()
        .shared_region_runtime
        .clone()
        .unwrap();
    let mut other = super::TransactionState::default();
    other.set_shared_region_runtime(Some(runtime));
    assert!(store.transaction_persistent_gc(small_slices(None)).is_err());
    instance
        .get_typed_func::<i32, ()>(&mut store, "set")?
        .call(&mut store, 10)?;
    drop(other);
    assert!(
        store
            .transaction_persistent_gc(small_slices(None))?
            .complete
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "value")?
            .call(&mut store, ())?,
        10
    );
    Ok(())
}

#[test]
fn durable_gc_public_requires_checked_persistent_storage() -> Result<()> {
    let (engine, module) = engine_and_module()?;
    let mut store = Store::new(&engine, ());
    let instance = Instance::new(&mut store, &module, &[])?;
    assert!(store.transaction_persistent_gc(small_slices(None)).is_err());
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 12)?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "value")?
            .call(&mut store, ())?,
        12
    );
    Ok(())
}

#[test]
fn durable_gc_public_completed_checkpoint_avoids_retracing_unchanged_heap() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_and_module()?;
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 256)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 64)?;
        assert!(
            store
                .transaction_persistent_gc(small_slices(None))?
                .complete
        );
    }
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    let progress = reopened.transaction_persistent_gc(small_slices(None))?;
    assert!(progress.complete);
    assert!(!progress.recovery_retraced);
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut reopened, "value")?
            .call(&mut reopened, ())?,
        64
    );
    Ok(())
}

#[test]
fn durable_gc_public_preserves_sparse_identity_frontier_after_reopen() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_and_module()?;
    let reserved;
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 256)?;
        let runtime = store
            .transaction_state()
            .shared_region_runtime
            .clone()
            .unwrap();
        reserved = runtime.allocate_persistent_object_id_at_least(10_000)?;
        assert!(
            store
                .transaction_persistent_gc(small_slices(None))?
                .complete
        );
    }
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut reopened, &module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut reopened, "seed")?
        .call(&mut reopened, 27)?;
    let identities = reopened
        .transaction_object_table()
        .persistent_object_ids()?;
    assert_eq!(identities.len(), 3);
    assert!(
        identities
            .iter()
            .all(|object| object.object_index > reserved.object_index)
    );
    Ok(())
}

/// The previous root manifest encoded every identity into one 64 KiB record.
/// Exercise the actual file-backed path beyond that limit and reopen its proof.
#[test]
fn durable_gc_public_pages_large_root_snapshot_and_reopens() -> Result<()> {
    const ROOTS: usize = 8200;
    let mut wat = String::from("(module (type $N (tstruct (field i32)))");
    for i in 0..ROOTS {
        wat.push_str(&format!(
            "(pglobal $r{i} (mut (tref null $N)) (tref.null $N))"
        ));
    }
    // Keep compiled frames small while retaining one transaction for all roots.
    const CHUNK: usize = 128;
    for part in 0..ROOTS.div_ceil(CHUNK) {
        wat.push_str(&format!("(tfunc $part{part}"));
        for i in part * CHUNK..((part + 1) * CHUNK).min(ROOTS) {
            wat.push_str(&format!(
                "(tglobal.set $r{i} (tstruct.new $N (i32.const {i})))"
            ));
        }
        wat.push(')');
    }
    wat.push_str("(tfunc (export \"seed\")");
    for part in 0..ROOTS.div_ceil(CHUNK) {
        wat.push_str(&format!("(tcall $part{part})"));
    }
    wat.push_str(") (tfunc (export \"first\") (result i32) (tstruct.get $N 0 (tref.cast_read (tglobal.get $r0))))");
    wat.push_str(&format!(
        "(tfunc (export \"last\") (result i32) (tstruct.get $N 0 (tref.cast_read (tglobal.get $r{})))))",
        ROOTS - 1
    ));
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, wat)?;
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 2048)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<(), ()>(&mut store, "seed")?
            .call(&mut store, ())?;
        let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
        assert!(report.complete);
        assert_eq!(report.marked_objects, ROOTS as u64);
    }
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut reopened, "first")?
            .call(&mut reopened, ())?,
        0
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut reopened, "last")?
            .call(&mut reopened, ())?,
        (ROOTS - 1) as i32
    );
    Ok(())
}

#[test]
fn durable_gc_public_prepublication_capture_restarts_after_reopen() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_and_module()?;
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 256)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 73)?;
        let first = store.transaction_persistent_gc(small_slices(Some(1)))?;
        assert!(!first.complete);
        assert_eq!(first.slices, 1);
        assert_eq!(first.durable_batches, 0);
        assert!(
            instance
                .get_typed_func::<i32, ()>(&mut store, "set")?
                .call(&mut store, 99)
                .is_err()
        );
    }
    // No manifest had published. Reopening discards preparation, which cannot
    // have reclaimed any object, and allows a fresh cycle over recovered roots.
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut reopened, "value")?
            .call(&mut reopened, ())?,
        73
    );
    for _ in 0..4096 {
        let report = reopened.transaction_persistent_gc(small_slices(Some(1)))?;
        assert!(report.slices <= 1, "slice limit exceeded: {report:?}");
        if report.complete {
            assert_eq!(
                instance
                    .get_typed_func::<(), i32>(&mut reopened, "alias")?
                    .call(&mut reopened, ())?,
                1
            );
            return Ok(());
        }
    }
    bail!("one-slice collection failed to finish")
}

#[test]
fn durable_gc_public_evacuates_mixed_chunk_preserving_alias_and_reopen() -> Result<()> {
    exercise_mixed_chunk_gc(None)
}

#[test]
fn durable_gc_public_recovers_uncertain_relocation_without_changing_aliases() -> Result<()> {
    exercise_mixed_chunk_gc(Some(MixedGcFault::CommitAck))
}

#[test]
fn durable_gc_public_retries_unpublished_copy_without_changing_aliases() -> Result<()> {
    exercise_mixed_chunk_gc(Some(MixedGcFault::CopyWrite))
}

#[derive(Clone, Copy, PartialEq)]
enum MixedGcFault {
    CopyWrite,
    CommitAck,
}

fn exercise_mixed_chunk_gc(fault: Option<MixedGcFault>) -> Result<()> {
    // One large publication creates sealed middle chunks containing only node
    // records. A later transaction keeps one node in such a chunk and drops the
    // array and all other nodes, forcing a real mixed-chunk evacuation.
    let wat = r#"(module
      (type $N (tstruct (field (mut i32))))
      (type $A (tarray (mut (tref null $N))))
      (pglobal $array (mut (tref null $A)) (tref.null $A))
      (pglobal $anchor (mut (tref null $N)) (tref.null $N))
      (tfunc (export "seed")
        (local $a (tref null $A)) (local $i i32)
        (local.set $a (tarray.new $A (tref.null $N) (i32.const 20000)))
        (loop $fill
          (tarray.set $A (tref.cast_write (local.get $a)) (local.get $i)
            (tstruct.new $N (local.get $i)))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br_if $fill (i32.lt_u (local.get $i) (i32.const 20000))))
        (tglobal.set $array (local.get $a)))
      (tfunc (export "prune")
        (tglobal.set $anchor
          (tarray.get $A (tref.cast_read (tglobal.get $array)) (i32.const 12000)))
        (tglobal.set $array (tref.null $A)))
      (tfunc (export "get") (result (tref null $N)) (tglobal.get $anchor))
      (tfunc (export "value") (result i32)
        (tstruct.get $N 0 (tref.cast_read (tglobal.get $anchor))))
      (tfunc (export "set") (param i32)
        (tstruct.set $N 0 (tref.cast_write (tglobal.get $anchor)) (local.get 0)))
      (tfunc (export "read") (param (tref null $N)) (result i32)
        (tstruct.get $N 0 (tref.cast_read (local.get 0))))
      (tfunc (export "same") (param (tref null $N)) (result i32)
        (tref.eq (local.get 0) (tglobal.get $anchor))))"#;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, wat)?;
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
        instance
            .get_typed_func::<(), ()>(&mut store, "prune")?
            .call(&mut store, ())?;
        let reference = {
            let mut scope = RootScope::new(&mut store);
            instance
                .get_typed_func::<(), Option<TransactionAnyRef>>(&mut scope, "get")?
                .call(&mut scope, ())?
                .unwrap()
                .to_owned_rooted(&mut scope)?
        };
        let runtime = store
            .transaction_state()
            .shared_region_runtime
            .clone()
            .unwrap();
        let (_, identity) = runtime
            .next_persistent_root(None)?
            .context("anchor root missing")?;
        let before = runtime
            .persistent_object_directory_entry(identity)?
            .context("anchor directory entry missing")?;
        if let Some(fault) = fault {
            let _fault = match fault {
                MixedGcFault::CopyWrite => {
                    super::durable_gc::cleaner::fail_after_next_copy_increment_for_test()
                }
                MixedGcFault::CommitAck => {
                    super::durable_gc::cleaner::fail_after_next_relocation_commit_for_test()
                }
            };
            let error = store
                .transaction_persistent_gc(TransactionPersistentGcConfig::default())
                .expect_err("injected cleaner fault must fire");
            assert!(
                format!("{error:#}").contains("injected"),
                "unexpected error: {error:#}"
            );
            assert!(
                instance
                    .get_typed_func::<(), i32>(&mut store, "value")?
                    .call(&mut store, ())
                    .is_err()
            );
        }
        let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
        assert!(report.complete);
        if fault != Some(MixedGcFault::CommitAck) {
            assert!(
                report.copied_objects >= 1,
                "no mixed chunk was evacuated: {report:?}"
            );
            assert!(report.copied_bytes > 0);
        }
        let after = runtime
            .persistent_object_directory_entry(identity)?
            .context("relocated anchor missing")?;
        assert_eq!(after.record_version, before.record_version);
        assert_eq!(after.directory_version, before.directory_version);
        assert_ne!(
            after.record_source.as_ref().unwrap().location,
            before.record_source.as_ref().unwrap().location
        );
        assert!(!report.reclaimed_chunks.is_empty());
        let mut scope = RootScope::new(&mut store);
        let alias = reference.to_rooted(&mut scope)?;
        assert_eq!(
            instance
                .get_typed_func::<Option<TransactionAnyRef>, i32>(&mut scope, "read")?
                .call(&mut scope, Some(alias))?,
            12000
        );
        assert_eq!(
            instance
                .get_typed_func::<Option<TransactionAnyRef>, i32>(&mut scope, "same")?
                .call(&mut scope, Some(alias))?,
            1
        );
        // This publication is newer than the GC checkpoint. Recovery must
        // replay it even though the old version's source was relocated.
        instance
            .get_typed_func::<i32, ()>(&mut scope, "set")?
            .call(&mut scope, 13000)?;
        assert_eq!(
            instance
                .get_typed_func::<Option<TransactionAnyRef>, i32>(&mut scope, "read")?
                .call(&mut scope, Some(alias))?,
            13000
        );
    }
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut reopened, "value")?
            .call(&mut reopened, ())?,
        13000
    );
    assert!(
        reopened
            .transaction_persistent_gc(TransactionPersistentGcConfig::default())?
            .complete
    );
    Ok(())
}
