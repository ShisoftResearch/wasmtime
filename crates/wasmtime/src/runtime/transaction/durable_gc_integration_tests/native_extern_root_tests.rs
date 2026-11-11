//! Real native storage, host GC and public transactional extern conversions.
//! Persistent global roots encode object identities/null, not native leaves.
use super::*;
use crate::runtime::vm::block_region::io_measurement;
use crate::{ExternRef, ExternType, Func, TransactionExternRef, Val};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const NATIVE_EXTERNS: &str = r#"(module
  (type $Node (tstruct (field $value (mut i32))))
  (tfunc $make (import "host" "make") (result texterntref))
  (tfunc $collect (import "host" "collect"))
  (pglobal $root (mut (tref null $Node)) (tref.null $Node))
  (pglobal $alias (mut (tref null $Node)) (tref.null $Node))
  (pglobal $external (mut texterntref) (tref.null textern))
  (tfunc (export "seed")
    (tglobal.set $root (tstruct.new $Node (i32.const 41)))
    (tglobal.set $alias (tglobal.get $root)))
  (tfunc (export "plain")
    (tstruct.set $Node $value (tref.cast_write (tglobal.get $root)) (i32.const 99))
    (tglobal.set $external (tcall $make))
    (tcall $collect))
  (tfunc (export "i31")
    (tstruct.set $Node $value (tref.cast_write (tglobal.get $root)) (i32.const 99))
    (tglobal.set $external (textern.convert_tany (tref.ti31 (i32.const 7))))
    (tcall $collect))
  (tfunc (export "wrap_object")
    (tglobal.set $external (textern.convert_tany (tglobal.get $root)))
    (tcall $collect))
  (tfunc (export "value") (result i32)
    (tstruct.get $Node $value (tref.cast_read (tglobal.get $root))))
  (tfunc (export "alias") (result i32)
    (tref.eq (tglobal.get $root) (tglobal.get $alias)))
  (tfunc (export "external") (result texterntref) (tglobal.get $external))
  (tfunc (export "external_value") (result i32)
    (tstruct.get $Node $value
      (tref.cast_read (tref.cast (tref $Node)
        (tany.convert_textern (tglobal.get $external)))))))"#;

fn native_module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, NATIVE_EXTERNS)?;
    Ok((engine, module))
}

fn instantiate(
    store: &mut Store<()>,
    module: &Module,
    collections: Arc<AtomicUsize>,
    makes: Arc<AtomicUsize>,
) -> Result<Instance> {
    // Use the public registration boundary and real rooted host data. The
    // reference is created before measuring the attempted transaction.
    let external = ExternRef::new(&mut *store, 704_u32)?;
    let external = TransactionExternRef::new_durable(&mut *store, external, 0x5741_5354, 704)?;
    let mut imports = module.imports();
    let ExternType::Func(make_ty) = imports.next().context("make import missing")?.ty() else {
        bail!("make import is not a function");
    };
    let ExternType::Func(collect_ty) = imports.next().context("collect import missing")?.ty()
    else {
        bail!("collect import is not a function");
    };
    let make = Func::new(&mut *store, make_ty, move |_caller, _params, results| {
        makes.fetch_add(1, Ordering::SeqCst);
        results[0] = Val::TransactionExternRef(Some(external.get()));
        Ok(())
    });
    let collect = Func::new(
        &mut *store,
        collect_ty,
        move |mut caller, _params, _results| {
            caller.gc(None)?;
            collections.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    Instance::new(store, module, &[make.into(), collect.into()])
}

fn check_node_and_alias(store: &mut Store<()>, instance: &Instance) -> Result<()> {
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut *store, "value")?
            .call(&mut *store, ())?,
        41
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut *store, "alias")?
            .call(&mut *store, ())?,
        1
    );
    Ok(())
}

fn check_null_external(store: &mut Store<()>, instance: &Instance) -> Result<()> {
    assert!(
        instance
            .get_typed_func::<(), Option<TransactionExternRef>>(&mut *store, "external")?
            .call(store, ())?
            .is_none()
    );
    Ok(())
}

fn reject_native_leaf(export: &str) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = native_module()?;
    let collections = Arc::new(AtomicUsize::new(0));
    let makes = Arc::new(AtomicUsize::new(0));
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(&module, &memory, &log, 96)?;
    let instance = instantiate(&mut store, &module, collections.clone(), makes.clone())?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;
    check_node_and_alias(&mut store, &instance)?;
    check_null_external(&mut store, &instance)?;
    let objects = store.transaction_object_table().persistent_object_ids()?;
    let before = std::fs::read(&log)?;
    {
        let _measurement = io_measurement::begin();
        let error = instance
            .get_typed_func::<(), ()>(&mut store, export)?
            .call(&mut store, ())
            .expect_err("a native persistent extern leaf must be refused before publication");
        assert!(
            format!("{error:#}").contains("native persistent extern leaf roots are unsupported"),
            "{error:#}"
        );
        let io = io_measurement::snapshot();
        assert_eq!(io.write_attempted_calls, 0);
        assert_eq!(io.flush_attempted_calls, 0);
        assert_eq!(io.fence_data_attempted_calls, 0);
        assert_eq!(io.fence_all_attempted_calls, 0);
    }
    // This proves the host GC ran after staging the attempted values, rather
    // than accepting a type-check failure before the transactional body.
    assert_eq!(collections.load(Ordering::SeqCst), 1);
    assert_eq!(makes.load(Ordering::SeqCst), usize::from(export == "plain"));
    assert_eq!(std::fs::read(&log)?, before);
    check_node_and_alias(&mut store, &instance)?;
    check_null_external(&mut store, &instance)?;
    assert_eq!(
        store.transaction_object_table().persistent_object_ids()?,
        objects
    );
    drop(store);

    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    let instance = instantiate(&mut reopened, &module, collections.clone(), makes)?;
    check_node_and_alias(&mut reopened, &instance)?;
    check_null_external(&mut reopened, &instance)?;
    assert_eq!(
        reopened
            .transaction_object_table()
            .persistent_object_ids()?,
        objects
    );
    assert_eq!(collections.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn native_persistent_plain_extern_rejection_preserves_mixed_transaction_and_cold_roots()
-> Result<()> {
    reject_native_leaf("plain")
}

#[test]
fn native_persistent_wrapped_i31_rejection_preserves_mixed_transaction_and_cold_roots() -> Result<()>
{
    reject_native_leaf("i31")
}

#[test]
fn native_persistent_object_extern_wrapper_reads_real_object_after_gc_and_cold_reopen() -> Result<()>
{
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = native_module()?;
    let collections = Arc::new(AtomicUsize::new(0));
    let makes = Arc::new(AtomicUsize::new(0));
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(&module, &memory, &log, 96)?;
    let instance = instantiate(&mut store, &module, collections.clone(), makes.clone())?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;
    instance
        .get_typed_func::<(), ()>(&mut store, "wrap_object")?
        .call(&mut store, ())?;
    assert_eq!(collections.load(Ordering::SeqCst), 1);
    assert_eq!(makes.load(Ordering::SeqCst), 0);
    check_node_and_alias(&mut store, &instance)?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "external_value")?
            .call(&mut store, ())?,
        41
    );
    drop(store);

    // The persisted root is a real object identity. Reopening must construct a
    // live extern wrapper and permit an actual typed object read, not merely
    // expose a non-null raw slot or reinterpret an object word as native GC.
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    let instance = instantiate(&mut reopened, &module, collections.clone(), makes)?;
    check_node_and_alias(&mut reopened, &instance)?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut reopened, "external_value")?
            .call(&mut reopened, ())?,
        41
    );
    assert_eq!(collections.load(Ordering::SeqCst), 1);
    Ok(())
}

// Checked module admission currently refuses every transactional table. These
// tests exercise that static API contract, not the lower-backend runtime leaf
// guard: neither the attempted transaction nor its imports may execute.
fn reject_checked_extern_table_module(registered_plain: bool) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, supported) = engine_and_module()?;
    let base = GRAPH
        .trim_end()
        .strip_suffix(')')
        .context("module delimiter missing")?;
    let imports = if registered_plain {
        r#"(tfunc $unsupported_make (import "host" "make") (result texterntref))
           (tfunc $unsupported_collect (import "host" "collect"))"#
    } else {
        r#"(tfunc $unsupported_collect (import "host" "collect"))"#
    };
    let base = base.replacen("(module", &format!("(module\n{imports}"), 1);
    let leaf = if registered_plain {
        "(tcall $unsupported_make)"
    } else {
        "(textern.convert_tany (tref.ti31 (i32.const 7)))"
    };
    let unsupported = Module::new(
        &engine,
        format!(
            r#"{base}
      (ttable $unsupported_table 1 texterntref)
      (tfunc (export "attempt_unsupported_table")
        (tstruct.set $Node $value (tref.cast_write (tglobal.get $root)) (i32.const 99))
        (ttable.set $unsupported_table (i32.const 0) {leaf})
        (tcall $unsupported_collect)))"#
        ),
    )?;
    let mut store = Store::new(&engine, ());
    let _external = if registered_plain {
        let external = ExternRef::new(&mut store, 704_u32)?;
        Some(TransactionExternRef::new_durable(
            &mut store,
            external,
            0x5741_5354,
            704,
        )?)
    } else {
        None
    };
    assert!(
        store
            .transaction_object_table()
            .persistent_object_ids()?
            .is_empty()
    );
    assert_eq!(std::fs::read_dir(directory.path())?.count(), 0);
    {
        let _measurement = io_measurement::begin();
        let error = store
            .create_transaction_storage(&unsupported, &memory, &log, 96)
            .expect_err("checked transactional-table admission must fail before creating files");
        assert!(
            format!("{error:#}")
                .contains("checked module storage does not support transactional tables"),
            "{error:#}"
        );
        let io = io_measurement::snapshot();
        assert_eq!(io.read_attempted_calls, 0);
        assert_eq!(io.write_attempted_calls, 0);
        assert_eq!(io.flush_attempted_calls, 0);
        assert_eq!(io.fence_data_attempted_calls, 0);
        assert_eq!(io.fence_all_attempted_calls, 0);
    }
    assert_eq!(std::fs::read_dir(directory.path())?.count(), 0);
    assert!(!memory.exists() && !log.exists());
    assert!(
        store
            .transaction_object_table()
            .persistent_object_ids()?
            .is_empty()
    );

    // The same Store and paths must still support the existing node-root-only
    // checked profile. Reuse its common graph and actual cold-read oracle.
    store.create_transaction_storage(&supported, &memory, &log, 96)?;
    let instance = Instance::new(&mut store, &supported, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 41)?;
    check_node_and_alias(&mut store, &instance)?;
    drop(store);
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&supported, &memory, &log)?;
    let instance = Instance::new(&mut reopened, &supported, &[])?;
    check_node_and_alias(&mut reopened, &instance)?;
    Ok(())
}

#[test]
fn checked_native_plain_extern_table_module_is_refused_without_files_or_io() -> Result<()> {
    reject_checked_extern_table_module(true)
}

#[test]
fn checked_native_wrapped_i31_table_module_is_refused_without_files_or_io() -> Result<()> {
    reject_checked_extern_table_module(false)
}
