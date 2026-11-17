#![cfg(all(feature = "transaction", unix))]

use wasmtime::_internal::transaction_persistence::{
    adopt_shared_runtime_for_test, create_checked_module_storage_for_test,
    create_shared_file_backed_runtime_for_test, module_fingerprint_bytes_for_test,
    open_checked_module_storage_for_test, reopen_and_recover_file_backed_region,
};
use wasmtime::{Collector, Config, Engine, Instance, Module, Store, TransactionModuleNamespace};

const MIXED: &str = r#"
(module
  (type $Node (tstruct (field $value (mut i32)) (field $next (mut (tref null $Node)))))
  (tglobal $scratch (export "scratch") (mut (tref null $Node)) (tref.null $Node))
  (tglobal $count (mut i32) (i32.const 7))
  (pglobal $bank (export "bank") (mut (tref null $Node)) (tref.null $Node))
  (tfunc (export "allocate") (param $value i32)
    (local $node (tref null write $Node))
    (local.set $node (tstruct.new $Node (local.get $value) (tref.null $Node)))
    (tstruct.set $Node $next (local.get $node) (local.get $node))
    (tglobal.set $scratch (local.get $node))
    (tglobal.set $count (local.get $value)))
  (tfunc (export "publish")
    (tglobal.set $bank (tglobal.get $scratch)))
  (func (export "abort_publish") (result i32)
    (tblock (result i32)
      ((tglobal.set $bank (tglobal.get $scratch)) (tfail (i32.const 17)))
      (else)))
  (tfunc (export "write") (param i32)
    (tstruct.set $Node $value (tref.cast_write (tglobal.get $scratch)) (local.get 0)))
  (tfunc (export "read") (result i32 i32 i32)
    (tstruct.get $Node $value (tref.cast_read (tglobal.get $bank)))
    (tglobal.get $count)
    (tref.eq (tglobal.get $scratch) (tglobal.get $bank)))
  (tfunc (export "scratch_value") (result i32)
    (tstruct.get $Node $value (tref.cast_read (tglobal.get $scratch))))
  (tfunc (export "scratch_is_null") (result i32) (tref.is_null (tglobal.get $scratch)))
  (tfunc (export "recovered") (result i32 i32 i32 i32)
    (tstruct.get $Node $value (tref.cast_read (tglobal.get $bank)))
    (tglobal.get $count)
    (tref.is_null (tglobal.get $scratch))
    (tref.eq (tglobal.get $bank)
      (tstruct.get $Node $next (tref.cast_read (tglobal.get $bank)))))
  (func (export "abort") (result i32)
    (tblock (result i32)
      ((tstruct.set $Node $value (tref.cast_write (tglobal.get $bank)) (i32.const 999))
       (tglobal.set $scratch (tstruct.new $Node (i32.const 999) (tref.null $Node)))
       (tglobal.set $count (i32.const 999))
       (tglobal.set $bank (tref.null $Node))
       (tfail (i32.const 19)))
      (else)))
  (tfunc (export "clear_scratch") (tglobal.set $scratch (tref.null $Node)))
  (tfunc (export "clear_bank") (tglobal.set $bank (tref.null $Node))))
"#;

fn engine(collector: Collector) -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .retain_wasm_bytecode(true)
        .collector(collector);
    Engine::new(&config)
}

fn instantiate(store: &mut Store<()>, module: &Module, bytes: &[u8]) -> wasmtime::Result<Instance> {
    Instance::new_with_transaction_module_namespace(
        store,
        module,
        &[],
        TransactionModuleNamespace::new(module_fingerprint_bytes_for_test(bytes)),
    )
}

/// Recovers a byte copy of the durable log, as a restart after a crash at this
/// point would. The live Store keeps execution ownership of the original files,
/// which rejects recovering them in place.
fn recover_crash_image(
    log: &std::path::Path,
) -> wasmtime::Result<wasmtime::_internal::transaction_persistence::TransactionPersistenceRecoveredRegion>
{
    let directory = tempfile::tempdir()?;
    let image = directory.path().join("log");
    std::fs::copy(log, &image)?;
    reopen_and_recover_file_backed_region(&image)
}

#[test]
fn binary_flags_exports_and_roundtrip_preserve_the_split() -> wasmtime::Result<()> {
    let bytes = wat::parse_str(
        r#"(module
        (tglobal (export "ti") i32 (i32.const 0))
        (pglobal (export "pi") i32 (i32.const 0))
        (tglobal (export "tm") (mut i32) (i32.const 0))
        (pglobal (export "pm") (mut i32) (i32.const 0)))"#,
    )?;
    let mut flags = Vec::new();
    let mut kinds = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(&bytes) {
        match payload? {
            wasmparser::Payload::GlobalSection(section) => {
                for global in section {
                    let global = global?;
                    flags.push((global.ty.mutable, global.ty.persistent));
                }
            }
            wasmparser::Payload::ExportSection(section) => {
                for export in section {
                    kinds.push(export?.kind);
                }
            }
            _ => {}
        }
    }
    assert_eq!(
        flags,
        [(false, false), (false, true), (true, false), (true, true)]
    );
    assert_eq!(
        kinds,
        [
            wasmparser::ExternalKind::TGlobal,
            wasmparser::ExternalKind::PGlobal,
            wasmparser::ExternalKind::TGlobal,
            wasmparser::ExternalKind::PGlobal,
        ]
    );
    let text = wasmprinter::print_bytes(&bytes).unwrap();
    assert!(text.contains("(pglobal"));
    let roundtrip = wat::parse_str(text)?;
    let engine = engine(Collector::Copying)?;
    Module::new(&engine, &roundtrip)?;
    let mut reencoded = wasm_encoder::Module::new();
    wasm_encoder::reencode::Reencode::parse_core_module(
        &mut wasm_encoder::reencode::RoundtripReencoder,
        &mut reencoded,
        wasmparser::Parser::new(0),
        &bytes,
    )?;
    assert_eq!(reencoded.finish(), bytes);
    let mut encoded = Vec::new();
    for (mutable, persistent) in flags {
        wasm_encoder::Encode::encode(
            &wasm_encoder::GlobalType {
                val_type: wasm_encoder::ValType::I32,
                namespace: wasm_encoder::EntityNamespace::Transactional,
                mutable,
                shared: false,
                persistent,
            },
            &mut encoded,
        );
    }
    assert_eq!(encoded, [0x7f, 0x40, 0x7f, 0x50, 0x7f, 0x41, 0x7f, 0x51]);
    Ok(())
}

#[test]
fn mismatched_exports_and_transaction_permissions_are_rejected() -> wasmtime::Result<()> {
    let engine = engine(Collector::Copying)?;
    for (declaration, export) in [("tglobal", "pglobal"), ("pglobal", "tglobal")] {
        let text = format!(
            "(module ({declaration} $slot (mut i32) (i32.const 0)) (export \"slot\" ({export} $slot)))"
        );
        assert!(Module::new(&engine, text).is_err());
    }
    for declaration in ["tglobal", "pglobal"] {
        let outside = format!(
            "(module ({declaration} $slot (mut i32) (i32.const 0)) (func (result i32) (tglobal.get $slot)))"
        );
        assert!(Module::new(&engine, outside).is_err());
        let denied = format!(
            "(module (type $Node (tstruct (field (mut i32)))) ({declaration} $slot (mut (tref null $Node)) (tref.null $Node)) (tfunc (tstruct.set $Node 0 (tglobal.get $slot) (i32.const 1))))"
        );
        assert!(Module::new(&engine, denied).is_err());
    }
    let malformed = [
        0, 97, 115, 109, 1, 0, 0, 0, 6, 6, 1, 0x7f, 0x10, 0x41, 0, 0x0b,
    ];
    assert!(Module::new(&engine, malformed).is_err());
    for kind in ["tglobal", "pglobal"] {
        let mut bytes = wat::parse_str(format!(
            "(module (import \"m\" \"slot\" ({kind} (mut i32))))"
        ))?;
        let flags = bytes
            .iter()
            .rposition(|byte| *byte == if kind == "pglobal" { 0x51 } else { 0x41 })
            .unwrap();
        bytes[flags] ^= 0x10;
        assert!(Module::new(&engine, &bytes).is_err());
    }
    Ok(())
}

#[test]
fn serialized_modules_preserve_global_persistence_types() -> wasmtime::Result<()> {
    let engine = engine(Collector::Copying)?;
    let module = Module::new(&engine, MIXED)?;
    let artifact = module.serialize()?;
    let module = unsafe { Module::deserialize(&engine, &artifact)? };
    let mut store = Store::new(&engine, ());
    let instance = Instance::new(&mut store, &module, &[])?;
    for (name, persistent) in [("scratch", false), ("bank", true)] {
        let global = instance
            .get_export(&mut store, name)
            .unwrap()
            .into_transactional_global()
            .unwrap();
        assert_eq!(global.ty(&store).is_persistent(), persistent);
    }
    instance
        .get_typed_func::<i32, ()>(&mut store, "allocate")?
        .call(&mut store, 10)?;
    instance
        .get_typed_func::<(), ()>(&mut store, "publish")?
        .call(&mut store, ())?;
    assert_eq!(
        instance
            .get_typed_func::<(), (i32, i32, i32)>(&mut store, "read")?
            .call(&mut store, ())?,
        (10, 10, 1)
    );
    Ok(())
}

#[test]
fn scalar_globals_commit_and_abort_in_both_categories() -> wasmtime::Result<()> {
    let engine = engine(Collector::Copying)?;
    for kind in ["tglobal", "pglobal"] {
        let module = Module::new(
            &engine,
            format!(
                r#"(module
          ({kind} $slot (mut i32) (i32.const 10))
          (tfunc (export "read") (result i32) (tglobal.get $slot))
          (tfunc (export "write") (param i32) (tglobal.set $slot (local.get 0)))
          (func (export "abort") (result i32)
            (tblock (result i32)
              ((tglobal.set $slot (i32.const 999)) (tfail (i32.const 7)))
              (else))))"#
            ),
        )?;
        let mut store = Store::new(&engine, ());
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "write")?
            .call(&mut store, 42)?;
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "abort")?
                .call(&mut store, ())?,
            7
        );
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "read")?
                .call(&mut store, ())?,
            42
        );
    }
    Ok(())
}

#[test]
fn imports_require_matching_persistence_and_use_provider_slots() -> wasmtime::Result<()> {
    let engine = engine(Collector::Copying)?;
    for provider_kind in ["tglobal", "pglobal"] {
        let provider = Module::new(
            &engine,
            format!(
                r#"(module
          ({provider_kind} $slot (export "slot") (mut i32) (i32.const 10))
          (tfunc (export "read") (result i32) (tglobal.get $slot)))"#
            ),
        )?;
        let mut store = Store::new(&engine, ());
        let provider = Instance::new(&mut store, &provider, &[])?;
        let slot = provider.get_export(&mut store, "slot").unwrap();
        let wasmtime::Extern::TransactionalGlobal(global) = &slot else {
            panic!("not a transactional global")
        };
        assert_eq!(
            global.ty(&store).is_persistent(),
            provider_kind == "pglobal"
        );
        for import_kind in ["tglobal", "pglobal"] {
            let consumer = Module::new(
                &engine,
                format!(
                    r#"(module
              (import "m" "slot" ({import_kind} $slot (mut i32)))
              (tfunc (export "write") (tglobal.set $slot (i32.const 42))))"#
                ),
            )?;
            let consumer = Instance::new(&mut store, &consumer, &[slot.clone()]);
            if provider_kind != import_kind {
                assert!(consumer.is_err());
            } else {
                consumer?
                    .get_typed_func::<(), ()>(&mut store, "write")?
                    .call(&mut store, ())?;
                assert_eq!(
                    provider
                        .get_typed_func::<(), i32>(&mut store, "read")?
                        .call(&mut store, ())?,
                    42
                );
            }
        }
    }
    Ok(())
}

#[test]
fn volatile_globals_keep_cycles_alive_without_publishing_and_are_reclaimed() -> wasmtime::Result<()>
{
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let engine = engine(collector)?;
        let text = MIXED.replace("(pglobal $bank", "(tglobal $bank");
        let bytes = wat::parse_str(text)?;
        let module = Module::new(&engine, &bytes)?;
        let directory = tempfile::tempdir()?;
        let memory = directory.path().join("memory");
        let log = directory.path().join("log");
        let mut store = Store::new(&engine, ());
        create_checked_module_storage_for_test(
            &mut store,
            &module,
            memory.clone(),
            log.clone(),
            64,
        )?;
        let instance = instantiate(&mut store, &module, &bytes)?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "allocate")?
            .call(&mut store, 10)?;
        instance
            .get_typed_func::<(), ()>(&mut store, "publish")?
            .call(&mut store, ())?;
        assert_eq!(store.transaction_gc()?.live_objects, 1);
        assert_eq!(
            instance
                .get_typed_func::<(), (i32, i32, i32)>(&mut store, "read")?
                .call(&mut store, ())?,
            (10, 10, 1)
        );
        assert!(
            recover_crash_image(&log)?
                .root_object_ids
                .is_empty()
        );
        instance
            .get_typed_func::<(), ()>(&mut store, "clear_scratch")?
            .call(&mut store, ())?;
        assert_eq!(store.transaction_gc()?.live_objects, 1);
        instance
            .get_typed_func::<(), ()>(&mut store, "clear_bank")?
            .call(&mut store, ())?;
        assert_eq!(store.transaction_gc()?.reclaimed_objects, 1);
        drop(store);
        let mut reopened = Store::new(&engine, ());
        open_checked_module_storage_for_test(&mut reopened, &module, memory, log)?;
        let instance = instantiate(&mut reopened, &module, &bytes)?;
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut reopened, "scratch_is_null")?
                .call(&mut reopened, ())?,
            1
        );
    }
    Ok(())
}

#[test]
fn mixed_globals_promote_without_changing_aliases_and_only_pglobal_recovers() -> wasmtime::Result<()>
{
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let engine = engine(collector)?;
        let bytes = wat::parse_str(MIXED)?;
        let module = Module::new(&engine, &bytes)?;
        let directory = tempfile::tempdir()?;
        let memory = directory.path().join("memory");
        let log = directory.path().join("log");
        let mut store = Store::new(&engine, ());
        create_checked_module_storage_for_test(
            &mut store,
            &module,
            memory.clone(),
            log.clone(),
            64,
        )?;
        let instance = instantiate(&mut store, &module, &bytes)?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "allocate")?
            .call(&mut store, 10)?;
        assert!(
            recover_crash_image(&log)?
                .root_object_ids
                .is_empty()
        );
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "abort_publish")?
                .call(&mut store, ())?,
            17
        );
        assert!(
            recover_crash_image(&log)?
                .root_object_ids
                .is_empty()
        );
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "scratch_value")?
                .call(&mut store, ())?,
            10
        );
        assert!(store.transaction_gc()?.volatile_capacity_bytes > 0);
        instance
            .get_typed_func::<(), ()>(&mut store, "publish")?
            .call(&mut store, ())?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "write")?
            .call(&mut store, 42)?;
        assert_eq!(
            instance
                .get_typed_func::<(), (i32, i32, i32)>(&mut store, "read")?
                .call(&mut store, ())?,
            (42, 10, 1)
        );
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "abort")?
                .call(&mut store, ())?,
            19
        );
        assert_eq!(
            instance
                .get_typed_func::<(), (i32, i32, i32)>(&mut store, "read")?
                .call(&mut store, ())?,
            (42, 10, 1)
        );
        store.transaction_gc()?;
        let roots = recover_crash_image(&log)?.root_object_ids;
        assert_eq!(roots.len(), 1);
        drop(store);
        let mut reopened = Store::new(&engine, ());
        open_checked_module_storage_for_test(&mut reopened, &module, memory, log.clone())?;
        let instance = instantiate(&mut reopened, &module, &bytes)?;
        assert_eq!(
            instance
                .get_typed_func::<(), (i32, i32, i32, i32)>(&mut reopened, "recovered")?
                .call(&mut reopened, ())?,
            (42, 7, 1, 1)
        );
        instance
            .get_typed_func::<(), ()>(&mut reopened, "clear_bank")?
            .call(&mut reopened, ())?;
        assert!(
            recover_crash_image(&log)?
                .root_object_ids
                .is_empty()
        );
    }
    Ok(())
}

#[test]
fn pglobal_only_initializers_and_object_updates_survive_reopen() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        for mutable in [false, true] {
            let global_type = if mutable {
                "(mut (tref null $Node))"
            } else {
                "(tref null $Node)"
            };
            let text = format!(
                r#"(module
              (type $Node (tstruct (field $value (mut i32))))
              (pglobal $root {global_type} (tstruct.new $Node (i32.const 10)))
              (tfunc (export "read") (result i32)
                (tstruct.get $Node $value (tref.cast_read (tglobal.get $root))))
              (tfunc (export "write") (param i32)
                (tstruct.set $Node $value (tref.cast_write (tglobal.get $root)) (local.get 0)))
              (func (export "abort") (result i32)
                (tblock (result i32)
                  ((tstruct.set $Node $value (tref.cast_write (tglobal.get $root)) (i32.const 999))
                   (tfail (i32.const 23)))
                  (else))))"#
            );
            let engine = engine(collector)?;
            let bytes = wat::parse_str(text)?;
            let module = Module::new(&engine, &bytes)?;
            let directory = tempfile::tempdir()?;
            let memory = directory.path().join("memory");
            let log = directory.path().join("log");
            let mut store = Store::new(&engine, ());
            create_checked_module_storage_for_test(
                &mut store,
                &module,
                memory.clone(),
                log.clone(),
                64,
            )?;
            let instance = instantiate(&mut store, &module, &bytes)?;
            assert_eq!(
                recover_crash_image(&log)?
                    .root_object_ids
                    .len(),
                1
            );
            instance
                .get_typed_func::<i32, ()>(&mut store, "write")?
                .call(&mut store, 42)?;
            assert_eq!(
                instance
                    .get_typed_func::<(), i32>(&mut store, "abort")?
                    .call(&mut store, ())?,
                23
            );
            assert_eq!(
                instance
                    .get_typed_func::<(), i32>(&mut store, "read")?
                    .call(&mut store, ())?,
                42
            );
            drop(store);
            let mut reopened = Store::new(&engine, ());
            open_checked_module_storage_for_test(&mut reopened, &module, memory, log)?;
            let instance = instantiate(&mut reopened, &module, &bytes)?;
            assert_eq!(
                instance
                    .get_typed_func::<(), i32>(&mut reopened, "read")?
                    .call(&mut reopened, ())?,
                42
            );
            instance
                .get_typed_func::<i32, ()>(&mut reopened, "write")?
                .call(&mut reopened, 77)?;
            assert_eq!(
                instance
                    .get_typed_func::<(), i32>(&mut reopened, "read")?
                    .call(&mut reopened, ())?,
                77
            );
        }
    }
    Ok(())
}

#[test]
fn volatile_globals_are_store_local_even_with_a_shared_region() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let engine = engine(collector)?;
        let module = Module::new(&engine, MIXED.replace("(pglobal $bank", "(tglobal $bank"))?;
        let directory = tempfile::tempdir()?;
        let log = directory.path().join("log");
        let runtime = create_shared_file_backed_runtime_for_test(
            directory.path().join("memory"),
            log.clone(),
            64,
        )?;
        let mut first = Store::new(&engine, ());
        let mut second = Store::new(&engine, ());
        adopt_shared_runtime_for_test(&mut first, &runtime)?;
        adopt_shared_runtime_for_test(&mut second, &runtime)?;
        let first_instance = Instance::new(&mut first, &module, &[])?;
        let second_instance = Instance::new(&mut second, &module, &[])?;
        first_instance
            .get_typed_func::<i32, ()>(&mut first, "allocate")?
            .call(&mut first, 10)?;
        second_instance
            .get_typed_func::<i32, ()>(&mut second, "allocate")?
            .call(&mut second, 20)?;
        for _round in 0..3 {
            assert_eq!(
                first_instance
                    .get_typed_func::<(), i32>(&mut first, "scratch_value")?
                    .call(&mut first, ())?,
                10
            );
            assert_eq!(
                second_instance
                    .get_typed_func::<(), i32>(&mut second, "scratch_value")?
                    .call(&mut second, ())?,
                20
            );
            assert_eq!(first.transaction_gc()?.live_objects, 1);
            assert_eq!(second.transaction_gc()?.live_objects, 1);
        }
        assert!(
            recover_crash_image(&log)?
                .root_object_ids
                .is_empty()
        );
    }
    Ok(())
}
