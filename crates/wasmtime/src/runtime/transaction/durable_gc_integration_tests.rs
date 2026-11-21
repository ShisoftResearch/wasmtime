use crate::prelude::*;
use crate::runtime::transaction::gc_test_support::GcTestPollBudget;
use crate::runtime::transaction::{Addressing, SelectedAddressing, TransactionAddressingMode};
// These tests exercise host-visible partial cycles and mutator admission.
// Both incremental collectors own this contract; Reference runs its synchronous
// collection, unsupported-config and actual-I/O recovery tests in `reference`.
#[cfg(any(
    feature = "transaction-gc-retained",
    feature = "transaction-gc-parallel"
))]
mod interleaved;
#[cfg(feature = "transaction-gc-offset-moving")]
mod moving_epoch_report_regression;
mod native_extern_root_tests;
mod pending_publication;
#[cfg(feature = "transaction-gc-reference")]
mod reference;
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
fn durable_gc_public_empty_heap_reopen_preserves_allocation_frontier() -> Result<()> {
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
            metadata_cache_bytes: Some(1),
            ..small_slices(None)
        },
        TransactionPersistentGcConfig {
            metadata_cache_bytes: Some(usize::MAX),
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
    let set = instance.get_typed_func::<i32, ()>(&mut store, "set")?;
    // Existing persistent members extend their physical chain under the shared
    // publication gate. Extra Store attachments block GC/promotion, not this
    // ordinary update; the collector must remain unavailable until detach.
    set.call(&mut store, 10)?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "value")?
            .call(&mut store, ())?,
        10
    );
    assert!(store.transaction_persistent_gc(small_slices(None)).is_err());
    drop(other);
    // Detaching restores exclusive collector admission.
    set.call(&mut store, 10)?;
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
    // Volatile publication is supported in both address ABIs. Durable GC still
    // requires checked persistent storage, and its refusal must preserve roots.
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 12)?;
    for after_gc_refusal in [false, true] {
        if after_gc_refusal {
            assert!(store.transaction_persistent_gc(small_slices(None)).is_err());
        }
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "value")?
                .call(&mut store, ())?,
            12
        );
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "alias")?
                .call(&mut store, ())?,
            1
        );
    }
    // The same graph in checked native storage supports the durable collector.
    let directory = tempfile::tempdir()?;
    let mut native = Store::new(&engine, ());
    native.create_transaction_storage(
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
        256,
    )?;
    let instance = Instance::new(&mut native, &module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut native, "seed")?
        .call(&mut native, 12)?;
    assert!(
        native
            .transaction_persistent_gc(small_slices(None))?
            .complete
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut native, "value")?
            .call(&mut native, ())?,
        12
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut native, "alias")?
            .call(&mut native, ())?,
        1
    );
    Ok(())
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn durable_gc_public_completed_control_checkpoint_retraces_preserved_heap() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_and_module()?;
    let previous_epoch;
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 256)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 64)?;
        let completed = store.transaction_persistent_gc(small_slices(None))?;
        assert!(completed.complete);
        previous_epoch = completed.epoch;
    }
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    let progress = reopened.transaction_persistent_gc(small_slices(None))?;
    assert!(progress.complete);
    // Control authority replaced the old PGC intent. Cold recovery traces its
    // current roots rather than trusting or dereferencing the superseded mark.
    assert!(progress.recovery_retraced);
    assert!(progress.epoch > previous_epoch);
    assert!(progress.marked_objects >= 3);
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut reopened, "value")?
            .call(&mut reopened, ())?,
        64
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

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn durable_gc_public_mixed_chunk_collection_preserves_alias_and_reopen() -> Result<()> {
    exercise_mixed_chunk_gc(None)
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn durable_gc_public_relocation_recovery_or_direct_compaction_rejection_preserves_aliases()
-> Result<()> {
    exercise_mixed_chunk_gc(Some(MixedGcFault::CommitAck))
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn durable_gc_public_copy_retry_or_direct_compaction_rejection_preserves_aliases() -> Result<()> {
    exercise_mixed_chunk_gc(Some(MixedGcFault::CopyWrite))
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn durable_gc_public_control_group_replay_or_direct_compaction_rejection() -> Result<()> {
    exercise_partial_group_install(false)
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn durable_gc_public_mixed_group_replay_or_direct_compaction_rejection() -> Result<()> {
    exercise_partial_group_install(true)
}

const OFFSET_ADDRESSING: bool = matches!(
    <SelectedAddressing as Addressing>::KIND,
    TransactionAddressingMode::PersistentOffset
);

fn exercise_partial_group_install(mixed: bool) -> Result<()> {
    if OFFSET_ADDRESSING {
        // Direct records cannot enter the object-table copy/install protocol.
        // Exercise its explicit rejection and the supported collector instead.
        return exercise_mixed_chunk_gc(Some(if mixed {
            MixedGcFault::CommitAck
        } else {
            MixedGcFault::CopyWrite
        }));
    }
    use super::persist::{
        GC_RELOCATION_STREAM, GcCopyCertificate, GcObjectValidation, RecoveredGcRecord,
    };
    use crate::runtime::vm::TxDataRecordHeader;
    use crate::runtime::vm::block_region::{capture_copy_certificates, discover_streams};
    // The small case leaves two live nodes in the ordinary writable tail, so
    // control preparation copies them. The large case puts adjacent survivors
    // in a sealed object-only chunk and exercises the mixed cleaner instead.
    let wat = r#"(module
      (type $N (tstruct (field (mut i32))))
      (type $A (tarray (mut (tref null $N))))
      (pglobal $array (mut (tref null $A)) (tref.null $A))
      (pglobal $first (mut (tref null $N)) (tref.null $N))
      (pglobal $second (mut (tref null $N)) (tref.null $N))
      (tfunc (export "seed") (param $count i32)
        (local $a (tref null $A)) (local $i i32)
        (local.set $a (tarray.new $A (tref.null $N) (local.get $count)))
        (loop $fill
          (tarray.set $A (tref.cast_write (local.get $a)) (local.get $i)
            (tstruct.new $N (local.get $i)))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br_if $fill (i32.lt_u (local.get $i) (local.get $count))))
        (tglobal.set $array (local.get $a)))
      (tfunc (export "prune") (param $index i32)
        (tglobal.set $first
          (tarray.get $A (tref.cast_read (tglobal.get $array)) (local.get $index)))
        (tglobal.set $second
          (tarray.get $A (tref.cast_read (tglobal.get $array))
            (i32.add (local.get $index) (i32.const 1))))
        (tglobal.set $array (tref.null $A)))
      (tfunc (export "get0") (result (tref null $N)) (tglobal.get $first))
      (tfunc (export "get1") (result (tref null $N)) (tglobal.get $second))
      (tfunc (export "value0") (result i32)
        (tstruct.get $N 0 (tref.cast_read (tglobal.get $first))))
      (tfunc (export "value1") (result i32)
        (tstruct.get $N 0 (tref.cast_read (tglobal.get $second))))
      (tfunc (export "set") (param $value i32)
        (tstruct.set $N 0 (tref.cast_write (tglobal.get $first)) (local.get $value))
        (tstruct.set $N 0 (tref.cast_write (tglobal.get $second))
          (i32.add (local.get $value) (i32.const 1))))
      (tfunc (export "read") (param (tref null $N)) (result i32)
        (tstruct.get $N 0 (tref.cast_read (local.get 0))))
      (tfunc (export "same0") (param (tref null $N)) (result i32)
        (tref.eq (local.get 0) (tglobal.get $first)))
      (tfunc (export "same1") (param (tref null $N)) (result i32)
        (tref.eq (local.get 0) (tglobal.get $second))))"#;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, wat)?;
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log_path = directory.path().join("log");
    let initial_value = if mixed { 12000 } else { 0 };
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log_path, 256)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, if mixed { 20000 } else { 2 })?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "prune")?
            .call(&mut store, initial_value)?;
        let mut references = Vec::new();
        for export in ["get0", "get1"] {
            let mut scope = RootScope::new(&mut store);
            references.push(
                instance
                    .get_typed_func::<(), Option<TransactionAnyRef>>(&mut scope, export)?
                    .call(&mut scope, ())?
                    .unwrap()
                    .to_owned_rooted(&mut scope)?,
            );
        }
        let runtime = store
            .transaction_state()
            .shared_region_runtime
            .clone()
            .unwrap();
        let mut roots = Vec::new();
        let mut cursor = None;
        while let Some((key, id)) = runtime.next_persistent_root(cursor)? {
            roots.push(id);
            cursor = Some((key, id));
        }
        assert_eq!(roots.len(), 2);
        let before = roots
            .iter()
            .map(|id| {
                runtime
                    .persistent_object_directory_entry(*id)?
                    .context("missing source")
            })
            .collect::<Result<Vec<_>>>()?;
        let aliases = roots
            .iter()
            .map(|id| {
                store
                    .transaction_object_table_mut()
                    .transaction_ref_handle_for_object_id(*id)
            })
            .collect::<Result<Vec<_>>>()?;
        {
            let _fault = super::copy_batch::fail_after_install_for_test(1);
            let error = store
                .transaction_persistent_gc(small_slices(None))
                .expect_err("partial group installation must fail maintenance");
            assert!(
                format!("{error:#}").contains("injected partial GC copy group installation"),
                "{error:#}"
            );
        }
        // Exactly one member reached RAM, but the same physical LP committed
        // both. Neither source may have been reclaimed on this error path.
        let mut changed = 0;
        for old in &before {
            let current = runtime
                .persistent_object_directory_entry(old.object_id)?
                .unwrap();
            changed += usize::from(
                current.record_source.as_ref().unwrap().location
                    != old.record_source.as_ref().unwrap().location,
            );
        }
        assert_eq!(
            changed, 1,
            "fault must interrupt a genuine multi-object installation"
        );
        let log = &store.transaction_state().durable_log;
        let entries = log.log_entries_for_test(GC_RELOCATION_STREAM);
        assert_eq!(entries.len(), 1, "both decisions must share one LP");
        let certificates = log.gc_page_reader()?.with_region_view(0, |view| {
            let entry = entries[0];
            let at = entry.data_block as usize * view.block_size() + entry.data_offset as usize;
            let header = TxDataRecordHeader::from_bytes(view.read(at, 24)?)?;
            let record = RecoveredGcRecord::decode_record(
                &view.read(at, 24 + header.payload_len as usize)?,
                GC_RELOCATION_STREAM,
                entry,
            )?;
            let group = GcCopyCertificate::decode_group(&record.payload)?;
            assert_eq!(group.len(), 2);
            assert_eq!(
                capture_copy_certificates(view, 0, &discover_streams(view)?)?,
                group
            );
            Ok(group)
        })?;
        assert_eq!(
            certificates[0].expected.chunk,
            certificates[1].expected.chunk
        );
        for certificate in &certificates {
            assert!(
                roots
                    .iter()
                    .any(|id| id.object_index == certificate.expected.object)
            );
            let mut source = GcObjectValidation::from_reference(certificate.expected, false)?;
            while !log.validate_gc_object_step(&mut source, 256, 1)?.done {}
            source.finish()?;
        }
        assert!(
            instance
                .get_typed_func::<i32, ()>(&mut store, "set")?
                .call(&mut store, 99)
                .is_err()
        );
        // No explicit replay or directory repair: the next public maintenance
        // call must recover every committed decision, including the member
        // missing from the helper's returned/accounted certificate vector.
        let completed = store.transaction_persistent_gc(small_slices(None))?;
        assert!(completed.complete);
        assert!(!completed.reclaimed_chunks.is_empty());
        for certificate in &certificates {
            let mut stale = GcObjectValidation::from_reference(certificate.expected, false)?;
            assert!(
                store
                    .transaction_state()
                    .durable_log
                    .validate_gc_object_step(&mut stale, 256, 1)
                    .is_err(),
                "completed replay must permit physical reclamation of every old source"
            );
        }
        for (index, id) in roots.iter().copied().enumerate() {
            let current = runtime.persistent_object_directory_entry(id)?.unwrap();
            let certificate = certificates
                .iter()
                .find(|c| c.expected.object == id.object_index)
                .unwrap();
            assert_eq!(
                current.record_source.as_ref().unwrap().location.data_block,
                certificate.replacement.block
            );
            assert_eq!(
                current.record_source.as_ref().unwrap().location.data_offset,
                certificate.replacement.offset
            );
            assert_eq!(current.record_version, before[index].record_version);
            assert_eq!(current.directory_version, before[index].directory_version);
            assert_eq!(
                store
                    .transaction_object_table_mut()
                    .object_id_for_transaction_ref_handle(aliases[index])?,
                id
            );
        }
        {
            let mut scope = RootScope::new(&mut store);
            for (index, reference) in references.iter().enumerate() {
                let alias = reference.to_rooted(&mut scope)?;
                assert_eq!(
                    instance
                        .get_typed_func::<Option<TransactionAnyRef>, i32>(&mut scope, "read")?
                        .call(&mut scope, Some(alias))?,
                    initial_value + index as i32
                );
                assert_eq!(
                    instance
                        .get_typed_func::<Option<TransactionAnyRef>, i32>(
                            &mut scope,
                            ["same0", "same1"][index]
                        )?
                        .call(&mut scope, Some(alias))?,
                    1
                );
            }
            instance
                .get_typed_func::<i32, ()>(&mut scope, "set")?
                .call(&mut scope, 31000)?;
            for (index, reference) in references.iter().enumerate() {
                let alias = reference.to_rooted(&mut scope)?;
                assert_eq!(
                    instance
                        .get_typed_func::<Option<TransactionAnyRef>, i32>(&mut scope, "read")?
                        .call(&mut scope, Some(alias))?,
                    31000 + index as i32
                );
            }
        }
    }
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log_path)?;
    let instance = Instance::new(&mut reopened, &module, &[])?;
    for (index, export) in ["value0", "value1"].into_iter().enumerate() {
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut reopened, export)?
                .call(&mut reopened, ())?,
            31000 + index as i32
        );
    }
    assert!(
        reopened
            .transaction_persistent_gc(small_slices(None))?
            .complete
    );
    for (index, export) in ["value0", "value1"].into_iter().enumerate() {
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut reopened, export)?
                .call(&mut reopened, ())?,
            31000 + index as i32
        );
    }
    Ok(())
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
        if OFFSET_ADDRESSING && fault.is_some() {
            let (state, objects) = store.transaction_state_and_object_table_mut();
            let error = state
                .compact_persistent_object_chunks_for_test(
                    objects,
                    &super::PersistentRecoveryGcReport::default(),
                )
                .expect_err("object-table compaction cannot relocate direct references");
            assert!(
                format!("{error:#}").contains("explicit object-table compaction is unsupported")
            );
            let unchanged = runtime
                .persistent_object_directory_entry(identity)?
                .unwrap();
            assert_eq!(unchanged.record_version, before.record_version);
            assert_eq!(unchanged.directory_version, before.directory_version);
            assert_eq!(
                unchanged.record_source.as_ref().unwrap().location,
                before.record_source.as_ref().unwrap().location
            );
            assert_eq!(
                instance
                    .get_typed_func::<(), i32>(&mut store, "value")?
                    .call(&mut store, ())?,
                12000
            );
        } else if let Some(fault) = fault {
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
        if !OFFSET_ADDRESSING && fault != Some(MixedGcFault::CommitAck) {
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
        if OFFSET_ADDRESSING
            && !<crate::runtime::transaction::SelectedGcFormat as crate::runtime::transaction::GcRecordFormat>::GC_MOVING_EPOCH
        {
            assert_eq!(report.copied_objects, 0);
            assert_eq!(report.copied_bytes, 0);
            assert_eq!(
                after.record_source.as_ref().unwrap().location,
                before.record_source.as_ref().unwrap().location
            );
        } else {
            assert_ne!(
                after.record_source.as_ref().unwrap().location,
                before.record_source.as_ref().unwrap().location
            );
        }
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

#[cfg(any(
    feature = "transaction-gc-retained",
    feature = "transaction-gc-parallel"
))]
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

#[cfg(any(feature = "transaction-gc-retained", feature = "transaction-gc-parallel"))]
mod incremental_gc {
    use super::*;

    // Requires an unfinished cycle between host calls.
    #[cfg_attr(
        any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
        ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
    )]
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

    // Requires an unfinished cycle between host calls.
    #[cfg_attr(
        any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
        ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
    )]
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


    // Requires an unfinished cycle between host calls.
    #[cfg_attr(
        any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
        ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
    )]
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

    // Requires an unfinished cycle between host calls.
    #[cfg_attr(
        any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
        ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
    )]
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
        let mut polls = GcTestPollBudget::new(
            "one-slice prepublication restart after reopen".into(),
            4096,
            crate::runtime::transaction::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT,
        );
        loop {
            let report = reopened.transaction_persistent_gc(small_slices(Some(1)))?;
            assert!(report.slices <= 1, "slice limit exceeded: {report:?}");
            let complete = report.complete;
            if !complete {
                assert!(
                    reopened
                        .transaction_state()
                        .shared_region_runtime_for_publication()
                        .unwrap()
                        .begin_user_transaction_region()
                        .is_err()
                );
            }
            polls.observe(report).with_context(|| {
                format!(
                    "prepublication restart phase={}",
                    reopened.transaction_state().durable_gc_phase()
                )
            })?;
            if complete {
                assert_eq!(
                    instance
                        .get_typed_func::<(), i32>(&mut reopened, "alias")?
                        .call(&mut reopened, ())?,
                    1
                );
                return Ok(());
            }
            polls.pending().with_context(|| {
                format!(
                    "prepublication restart phase={}, committed_progress={:?}",
                    reopened.transaction_state().durable_gc_phase(),
                    reopened
                        .transaction_state()
                        .committed_gc_progress_for_test()
                )
            })?;
        }
    }
}
