use super::*;
#[cfg(all(
    feature = "transaction-address-offset",
    feature = "cranelift",
    feature = "wat"
))]
use crate::AsContextMut;
use wasmtime_environ::{WasmHeapType, WasmRefType};

fn transaction_any_type() -> WasmValType {
    WasmValType::Ref(WasmRefType {
        nullable: true,
        heap_type: WasmHeapType::Any,
        transactional: true,
    })
}

#[test]
fn snapshot_reference_tags_keep_native_and_transaction_domains_separate() -> Result<()> {
    let snapshot = global_snapshot_from_tag(6, 1)?;
    assert_eq!(snapshot, GlobalSnapshot::TxnRef(1));
    ensure_global_snapshot_type(snapshot, transaction_any_type())?;
    assert!(ensure_global_snapshot_type(GlobalSnapshot::GcRef(1), transaction_any_type()).is_err());
    let extern_type = WasmValType::Ref(WasmRefType {
        transactional: true,
        ..WasmRefType::EXTERNREF
    });
    ensure_global_snapshot_type(GlobalSnapshot::GcRef(0), extern_type)?;
    assert!(ensure_global_snapshot_type(snapshot, extern_type).is_err());
    assert!(global_snapshot_from_tag(4, 1 << 32).is_err());
    assert_eq!(global_snapshot_bytes(GlobalSnapshot::GcRef(1))?.len(), 4);
    assert_eq!(
        global_snapshot_bytes(GlobalSnapshot::ExternalizedRef {
            wrapper: 1,
            inner: TransactionRefBits::MAX
        })?
        .len(),
        4
    );
    assert_eq!(
        global_snapshot_bytes(snapshot)?,
        TransactionRefBits::to_ne_bytes(1)
    );
    Ok(())
}

#[cfg(feature = "transaction-address-offset")]
mod offset {
    use super::*;

    #[cfg(all(feature = "cranelift", feature = "wat"))]
    #[test]
    fn snapshot_global_and_table_slots_round_trip_high_reference_bits() -> Result<()> {
        use crate::runtime::transaction::direct_address::PersistentDirectRef;

        let engine = crate::Engine::default();
        let module = crate::Module::new(
            &engine,
            "(module (tglobal (mut tanyref) (tref.null tany)) (ttable 1 tanyref))",
        )?;
        let mut store = crate::Store::new(&engine, ());
        let instance = crate::Instance::new(&mut store, &module, &[])?;
        let instance = instance.id();
        let vm_store = store.as_context_mut().0;
        for generation in [1, 2048, 4096, 8191] {
            let raw = PersistentDirectRef::new(0x1_0000_0040, generation)?.as_raw();
            let snapshot = global_snapshot_from_tag(6, raw)?;
            let mut global = global_definition_ptr(vm_store, instance, TGlobalIndex::from_u32(0))?;
            write_transaction_global_snapshot(
                vm_store.store_opaque_mut(),
                unsafe { global.as_mut() },
                transaction_any_type(),
                snapshot,
            )?;
            let read = read_global_snapshot(
                vm_store,
                instance,
                TGlobalIndex::from_u32(0),
                transaction_any_type(),
            )?;
            assert_eq!(read, snapshot);
            assert_eq!(global_snapshot_bytes(read)?, raw.to_ne_bytes());

            let snapshot = table_element_snapshot_from_raw(
                TableElementType::TransactionRef,
                core::ptr::with_exposed_provenance_mut(usize::try_from(raw)?),
            )?;
            assert_eq!(snapshot, TableElementSnapshot::TxnRef(raw));
            write_table_element_snapshot(vm_store, instance, 0, 0, snapshot)?;
            let granule = collect_current_table_granule(vm_store, instance, 0, 0, 1)?;
            assert_eq!(granule.elements(), &[snapshot]);
            assert_eq!(
                table_element_snapshot_to_raw(granule.elements()[0]).addr() as u64,
                raw
            );
            // No admitted storage exists: a direct read must fail, without falling
            // back to a table-addressed/native-GC interpretation of its low bits.
            assert!(live_transaction_table_snapshot_for_read(vm_store, snapshot).is_err());
        }
        Ok(())
    }

    #[cfg(feature = "transaction-mvcc")]
    mod mvcc {
        use super::*;

        #[cfg(all(feature = "cranelift", feature = "wat", unix))]
        #[test]
        fn mvcc_compiled_global_snapshot_alias_follows_persistent_object_point_updates()
        -> Result<()> {
            let mut config = crate::Config::new();
            config.wasm_gc(true).retain_wasm_bytecode(true);
            let engine = crate::Engine::new(&config)?;
            let module = crate::Module::new(
                &engine,
                r#"(module
          (type $N (tstruct (field (mut i32))))
          (pglobal $root (mut (tref null $N)) (tref.null $N))
          (tglobal $alias (mut (tref null $N)) (tref.null $N))
          (tfunc (export "seed")
            (tglobal.set $root (tstruct.new $N (i32.const 17)))
            (tglobal.set $alias (tglobal.get $root)))
          (tfunc (export "update") (param i32)
            (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (local.get 0)))
          (tfunc (export "read") (result i32)
            (tstruct.get $N 0 (tref.cast_read (tglobal.get $alias)))))"#,
            )?;
            let directory = tempfile::tempdir()?;
            let mut store = crate::Store::new(&engine, ());
            store.create_transaction_storage(
                &module,
                directory.path().join("memory"),
                directory.path().join("log"),
                64,
            )?;
            let instance = crate::Instance::new(&mut store, &module, &[])?;
            instance
                .get_typed_func::<(), ()>(&mut store, "seed")?
                .call(&mut store, ())?;
            let read = instance.get_typed_func::<(), i32>(&mut store, "read")?;
            let update = instance.get_typed_func::<i32, ()>(&mut store, "update")?;
            assert_eq!(read.call(&mut store, ())?, 17);
            let table_history = {
                let current = read_global_snapshot(
                    store.as_context_mut().0,
                    instance.id(),
                    TGlobalIndex::from_u32(1),
                    transaction_any_type(),
                )?;
                let GlobalSnapshot::PersistentObjectRef(object) =
                    semantic_transaction_global_snapshot(
                        store.as_context_mut().0.store_opaque_mut(),
                        current,
                    )?
                else {
                    bail!("MVCC global alias did not normalize to an object identity");
                };
                // Checked storage deliberately rejects transactional tables. Exercise
                // the same physical table materializer with a retained semantic alias;
                // VersionTable retention itself is covered by the domain test.
                TableElementSnapshot::PersistentObjectRef(object)
            };
            for value in [23, 31, 47] {
                let before = read_global_snapshot(
                    store.as_context_mut().0,
                    instance.id(),
                    TGlobalIndex::from_u32(1),
                    transaction_any_type(),
                )?;
                update.call(&mut store, value)?;
                let after = read_global_snapshot(
                    store.as_context_mut().0,
                    instance.id(),
                    TGlobalIndex::from_u32(1),
                    transaction_any_type(),
                )?;
                assert_eq!(
                    before, after,
                    "an unchanged global alias retains its physical word across point updates"
                );
                assert_eq!(read.call(&mut store, ())?, value);
                let GlobalSnapshot::TxnRef(current) = after else {
                    bail!("live global alias is not a transaction word")
                };
                let materialized = materialize_transaction_table_snapshot(
                    store.as_context_mut().0.store_opaque_mut(),
                    table_history,
                )?;
                let TableElementSnapshot::TxnRef(materialized) = materialized else {
                    bail!("materialized table alias is not a transaction word")
                };
                assert_eq!(
                    transaction_identity::transaction_ref_eq(
                        store.as_context_mut().0.store_opaque_mut(),
                        current,
                        materialized,
                    )?,
                    1,
                    "old global and freshly materialized table words retain one identity"
                );
            }
            Ok(())
        }

        #[test]
        #[cfg(all(feature = "cranelift", feature = "wat", unix))]
        fn mvcc_grown_table_slots_use_committed_destinations_before_mapping_install() -> Result<()>
        {
            use crate::{AsContextMut, Config, Engine, Instance, Module, Store, Val};
            let mut config = Config::new();
            config.wasm_gc(true);
            let engine = Engine::new(&config)?;
            let module = Module::new(
                &engine,
                r#"(module
      (type $N (tstruct (field (mut i32))))
      (pglobal $root (export "root") (mut (tref null $N)) (tref.null $N))
      (ttable $table (export "table") 0 (tref null $N))
      (tfunc (export "seed")
        (tglobal.set $root (tstruct.new $N (i32.const 10))))
      (tfunc (export "grow-update") (param $v i32)
        (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (local.get $v))
        (drop (ttable.grow $table (tglobal.get $root) (i32.const 1))))
      (tfunc (export "read-slot") (param i32) (result i32)
        (tstruct.get $N 0 (tref.cast_read (ttable.get $table (local.get 0))))))"#,
            )?;
            let directory = tempfile::tempdir()?;
            let mut store = Store::new(&engine, ());
            // Exercise the native runtime table path. Checked-module storage separately
            // rejects transactional tables and is not being bypassed or advertised here.
            store
                .as_context_mut()
                .0
                .transaction_create_file_backed_storage_for_test(
                    directory.path().join("memory"),
                    directory.path().join("log"),
                    64,
                )?;
            let instance = Instance::new(&mut store, &module, &[])?;
            instance
                .get_typed_func::<(), ()>(&mut store, "seed")?
                .call(&mut store, ())?;
            let root = instance
                .get_transactional_global(&mut store, "root")
                .unwrap();
            let table = instance
                .get_transactional_table(&mut store, "table")
                .unwrap();
            let update = instance.get_typed_func::<i32, ()>(&mut store, "grow-update")?;
            let read_slot = instance.get_typed_func::<i32, i32>(&mut store, "read-slot")?;
            let mut previous = None;
            for (index, value) in [23, 31, 47].into_iter().enumerate() {
                update.call(&mut store, value)?;
                let Val::TransactionRef(root) = root.get(&mut store) else {
                    panic!("transaction root required")
                };
                let expected = root.object_raw(store.as_context_mut().0).unwrap();
                assert!(
                    previous.is_none_or(|old| old == expected),
                    "unchanged root word"
                );
                previous = Some(expected);
                assert_eq!(table.size(&store), (index + 1) as u64);
                for slot in 0..=index {
                    let Val::TransactionRef(element) = table.get(&mut store, slot as u64).unwrap()
                    else {
                        panic!("transaction table element required")
                    };
                    let raw = element.object_raw(store.as_context_mut().0).unwrap();
                    assert_eq!(
                        transaction_identity::transaction_ref_eq(
                            store.as_context_mut().0.store_opaque_mut(),
                            raw,
                            expected,
                        )?,
                        1,
                        "every table slot has the root identity"
                    );
                    assert_eq!(
                        read_slot.call(&mut store, slot as i32)?,
                        value,
                        "old and newly grown table slots must read the latest physical version"
                    );
                }
            }
            Ok(())
        }
    }
}
