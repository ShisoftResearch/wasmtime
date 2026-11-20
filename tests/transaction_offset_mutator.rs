//! Native semantic regressions for managed offset mutator safepoints.
//!
//! The loops exercise the compiled polling sites but do not count polls or prove
//! their budget: internal mechanism tests own that assertion. Persistent GC is
//! requested only after a guest call has returned/trapped/aborted, never while an
//! MVCC snapshot or suspended Wasm frame remains active.
#![cfg(all(feature = "transaction-address-offset", unix))]

use std::collections::BTreeMap;
use std::path::Path;
use wasmtime::_internal::transaction_persistence::offset_forward_chain_publications_for_test;
use wasmtime::{
    Caller, Collector, Config, Engine, Func, Instance, Module, OwnedTransactionAnyRef, RootScope,
    Store, TransactionAnyRef, TransactionComponentConfig, TransactionLoggingScheme,
    TransactionPersistentCollector, TransactionPersistentGcConfig, TransactionStorageConfig,
    TransactionStorageMode, Trap,
};

const GRAPH: &str = r#"
(module
  (tfunc $observe (import "host" "observe") (param (tref tany)))
  (rec
    (type $Node (tstruct (field $value (mut i32))
      (field $next (mut (tref null $Node))))))
  (type $Aliases (tarray (mut (tref null $Node))))
  (type $Values (tarray (mut i32)))
  (pglobal $root (mut (tref null $Node)) (tref.null $Node))
  (pglobal $aliases (mut (tref null $Aliases)) (tref.null $Aliases))
  (pglobal $values (mut (tref null $Values)) (tref.null $Values))

  (tfunc (export "initialize")
    (local $node (tref null write $Node))
    (if (i32.eqz (tref.is_null (tglobal.get $root))) (then unreachable))
    (local.set $node (tstruct.new $Node (i32.const 10) (tref.null $Node)))
    (tstruct.set $Node $next (local.get $node) (local.get $node))
    (tglobal.set $root (local.get $node))
    (tglobal.set $aliases (tarray.new_fixed $Aliases 2 (local.get $node) (local.get $node)))
    (tglobal.set $values (tarray.new $Values (i32.const 20) (i32.const 2))))

  (tfunc (export "root") (result (tref $Node))
    (tref.as_non_null (tglobal.get $root)))
  (tfunc (export "values") (result (tref $Values))
    (tref.as_non_null (tglobal.get $values)))
  (tfunc (export "read_alias") (param (tref $Node)) (result i32 i32 i32)
    (local $node (tref null read $Node))
    (local.set $node (tref.cast_read (local.get 0)))
    (tstruct.get $Node $value (local.get $node))
    (tref.eq (local.get 0) (tstruct.get $Node $next (local.get $node)))
    (tref.eq (local.get 0) (tglobal.get $root)))
  (tfunc (export "read_values") (param (tref $Values)) (result i32)
    (tarray.get $Values (tref.cast_read (local.get 0)) (i32.const 0)))

  (tfunc $read (export "read") (result i32 i32 i32)
    (local $node (tref null read $Node))
    (local $aliases (tref null read $Aliases))
    (local.set $node (tref.cast_read (tglobal.get $root)))
    (local.set $aliases (tref.cast_read (tglobal.get $aliases)))
    (tstruct.get $Node $value (local.get $node))
    (tarray.get $Values (tref.cast_read (tglobal.get $values)) (i32.const 0))
    (i32.and
      (tref.eq (tglobal.get $root) (tstruct.get $Node $next (local.get $node)))
      (i32.and
        (tref.eq (tglobal.get $root) (tarray.get $Aliases (local.get $aliases) (i32.const 0)))
        (tref.eq (tglobal.get $root) (tarray.get $Aliases (local.get $aliases) (i32.const 1))))))

  ;; Casts are outside the loop: gets must safely reuse/reacquire their scoped
  ;; permissions across automatic budget polls, rather than recasting each lap.
  (tfunc (export "hot_precast_loop") (param $count i32) (result i32 i32 i32)
    (local $node (tref null read $Node))
    (local $values (tref null read $Values))
    (local $i i32) (local $nodes i32) (local $arrays i32)
    (local.set $node (tref.cast_read (tglobal.get $root)))
    (local.set $values (tref.cast_read (tglobal.get $values)))
    (block $done
      (br_if $done (i32.eqz (local.get $count)))
      (loop $again
        (local.set $nodes (i32.add (local.get $nodes) (tstruct.get $Node $value (local.get $node))))
        (local.set $arrays (i32.add (local.get $arrays) (tarray.get $Values (local.get $values) (i32.const 0))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br_if $again (i32.lt_u (local.get $i) (local.get $count)))))
    (local.get $nodes) (local.get $arrays)
    (tref.eq (tglobal.get $root) (tstruct.get $Node $next (local.get $node))))

  ;; The backedge body has only integer operations. Both the original raw tref
  ;; and its pre-cast form remain live and are used after the loop.
  (tfunc (export "integer_backedges") (param $count i32) (result i32 i32 i32 i32)
    (local $raw (tref null $Node)) (local $node (tref null read $Node))
    (local $before i32) (local $i i32) (local $sum i32)
    (local.set $raw (tglobal.get $root))
    (local.set $node (tref.cast_read (local.get $raw)))
    (local.set $before (tstruct.get $Node $value (local.get $node)))
    (block $done
      (br_if $done (i32.eqz (local.get $count)))
      (loop $integers
        (local.set $sum (i32.add (local.get $sum) (local.get $i)))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br_if $integers (i32.lt_u (local.get $i) (local.get $count)))))
    (local.get $before)
    (tstruct.get $Node $value (local.get $node))
    (i32.and (tref.eq (local.get $raw) (tglobal.get $root))
      (tref.eq (local.get $raw) (tstruct.get $Node $next (local.get $node))))
    (local.get $sum))

  (tfunc $write (export "write") (param i32) (result i32 i32)
    (tstruct.set $Node $value (tref.cast_write (tglobal.get $root)) (local.get 0))
    (tarray.set $Values (tref.cast_write (tglobal.get $values)) (i32.const 0) (local.get 0))
    (tstruct.get $Node $value (tref.cast_read (tglobal.get $root)))
    (tarray.get $Values (tref.cast_read (tglobal.get $values)) (i32.const 0)))
  (tfunc (export "trap_after_update") (param i32)
    (tcall $write (local.get 0)) drop drop
    (drop (tstruct.get $Node $value (tref.cast_read (tglobal.get $root))))
    unreachable)
  (func (export "abort_after_update") (param i32) (result i32)
    (tblock (result i32)
      ((tcall $write (local.get 0)) drop drop
       (tglobal.set $root (tref.null $Node))
       (tglobal.set $aliases (tref.null $Aliases))
       (tglobal.set $values (tref.null $Values))
       (tfail (i32.const 7)))
      (else)))

  (tfunc (export "host_roundtrip") (param $count i32) (result i32 i32 i32 i32)
    (local $raw (tref null $Node)) (local $node (tref null read $Node))
    (local $values (tref null read $Values))
    (local $before i32) (local $i i32)
    (local.set $raw (tglobal.get $root))
    (local.set $node (tref.cast_read (local.get $raw)))
    (local.set $values (tref.cast_read (tglobal.get $values)))
    (local.set $before (tstruct.get $Node $value (local.get $node)))
    (tcall $observe (tref.as_non_null (local.get $raw)))
    (block $done
      (br_if $done (i32.eqz (local.get $count)))
      (loop $again
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br_if $again (i32.lt_u (local.get $i) (local.get $count)))))
    (local.get $before)
    (tstruct.get $Node $value (local.get $node))
    (tarray.get $Values (local.get $values) (i32.const 0))
    (i32.and (tref.eq (local.get $raw) (tglobal.get $root))
      (tref.eq (local.get $raw) (tstruct.get $Node $next (local.get $node)))))
)
"#;

#[derive(Default)]
struct HostState {
    captured: Option<OwnedTransactionAnyRef>,
    observations: Vec<(i32, i32, i32)>,
}

fn engine() -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .retain_wasm_bytecode(true)
        .collector(Collector::Copying);
    Engine::new(&config)
}

fn collector() -> wasmtime::Result<TransactionPersistentCollector> {
    [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::Reference,
        TransactionPersistentCollector::ParallelSnapshot,
    ]
    .into_iter()
    .find(|collector| collector.is_available())
    .ok_or_else(|| wasmtime::format_err!("enable a transaction-gc-* collector"))
}

fn observe(
    mut caller: Caller<'_, HostState>,
    reference: TransactionAnyRef,
) -> wasmtime::Result<()> {
    let captured = reference.to_owned_rooted(&mut caller)?;
    caller.data_mut().captured = Some(captured);
    let read = caller
        .get_export("read_alias")
        .and_then(|export| export.into_func())
        .ok_or_else(|| wasmtime::format_err!("missing nested read_alias"))?
        .typed::<TransactionAnyRef, (i32, i32, i32)>(&caller)?;
    let value = read.call(&mut caller, reference)?;
    caller.data_mut().observations.push(value);
    // Host heap collection is supported here. Persistent collection/movement
    // is deliberately deferred until the outer Wasm transaction has returned.
    caller.gc(None)?;
    Ok(())
}

fn open(directory: &Path, create: bool) -> wasmtime::Result<(Store<HostState>, Instance)> {
    let engine = engine()?;
    let module = Module::new(&engine, GRAPH)?;
    let mut store = Store::new(&engine, HostState::default());
    let mut config = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: directory.join("memory"),
        log_path: directory.join("log"),
        mode: if create {
            TransactionStorageMode::Create { log_blocks: 64 }
        } else {
            TransactionStorageMode::Open
        },
    });
    config.persistent_collector = collector()?;
    store.configure_transaction_components(&module, &config)?;
    let callback = Func::wrap(&mut store, observe);
    let instance = Instance::new(&mut store, &module, &[callback.into()])?;
    if create {
        instance
            .get_typed_func::<(), ()>(&mut store, "initialize")?
            .call(&mut store, ())?;
    }
    Ok((store, instance))
}

fn check(
    store: &mut Store<HostState>,
    instance: Instance,
    node: i32,
    values: i32,
) -> wasmtime::Result<()> {
    assert_eq!(
        instance
            .get_typed_func::<(), (i32, i32, i32)>(&mut *store, "read")?
            .call(store, ())?,
        (node, values, 1),
        "persistent aliases and the self-cycle must agree"
    );
    Ok(())
}

fn write(store: &mut Store<HostState>, instance: Instance, value: i32) -> wasmtime::Result<()> {
    assert_eq!(
        instance
            .get_typed_func::<i32, (i32, i32)>(&mut *store, "write")?
            .call(store, value)?,
        (value, value)
    );
    Ok(())
}

fn collect(store: &mut Store<HostState>) -> wasmtime::Result<()> {
    let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    assert!(
        report.complete,
        "quiescent GC must remain accessible after unwinding mutator state"
    );
    Ok(())
}

struct Aliases {
    root: OwnedTransactionAnyRef,
    values: OwnedTransactionAnyRef,
}
impl Aliases {
    fn capture(store: &mut Store<HostState>, instance: Instance) -> wasmtime::Result<Self> {
        let root = instance.get_typed_func::<(), TransactionAnyRef>(&mut *store, "root")?;
        let values = instance.get_typed_func::<(), TransactionAnyRef>(&mut *store, "values")?;
        let mut scope = RootScope::new(store);
        Ok(Self {
            root: root.call(&mut scope, ())?.to_owned_rooted(&mut scope)?,
            values: values.call(&mut scope, ())?.to_owned_rooted(&mut scope)?,
        })
    }
    fn check(
        &self,
        store: &mut Store<HostState>,
        instance: Instance,
        node: i32,
        value: i32,
    ) -> wasmtime::Result<()> {
        let read = instance
            .get_typed_func::<TransactionAnyRef, (i32, i32, i32)>(&mut *store, "read_alias")?;
        let values =
            instance.get_typed_func::<TransactionAnyRef, i32>(&mut *store, "read_values")?;
        let mut scope = RootScope::new(store);
        let root = self.root.to_rooted(&mut scope)?;
        assert_eq!(read.call(&mut scope, root)?, (node, 1, 1));
        let array = self.values.to_rooted(&mut scope)?;
        assert_eq!(values.call(&mut scope, array)?, value);
        Ok(())
    }
}

#[test]
fn hot_precast_loop_keeps_graph_identity_and_only_changes_written_versions() -> wasmtime::Result<()>
{
    let directory = tempfile::tempdir()?;
    {
        let (mut store, instance) = open(directory.path(), true)?;
        let aliases = Aliases::capture(&mut store, instance)?;
        let before = offset_forward_chain_publications_for_test(&mut store)?;
        assert_eq!(before.objects.len(), 3);
        let hot =
            instance.get_typed_func::<i32, (i32, i32, i32)>(&mut store, "hot_precast_loop")?;
        assert_eq!(hot.call(&mut store, 257)?, (2570, 5140, 1));
        write(&mut store, instance, 41)?;
        assert_eq!(hot.call(&mut store, 257)?, (10537, 10537, 1));
        let after = offset_forward_chain_publications_for_test(&mut store)?;
        assert_eq!(before.root_object_ids, after.root_object_ids);
        let previous: BTreeMap<_, _> = before.objects.iter().map(|o| (o.object_id, o)).collect();
        assert_eq!(after.objects.len(), previous.len());
        if TransactionLoggingScheme::compiled() == TransactionLoggingScheme::Zero {
            let mut advanced = 0;
            for object in &after.objects {
                let old = previous[&object.object_id].version;
                assert!(object.version >= old);
                advanced += usize::from(object.version > old);
            }
            assert_eq!(
                advanced, 2,
                "reads and polls must not rewrite the unmodified alias array"
            );
        } else {
            // In-place homes (D1): a commit overwrites the written objects'
            // homes and keeps their record headers, versions included. The
            // root and the value array changed bytes in place; the alias
            // array is untouched.
            let mut overwritten = 0;
            for object in &after.objects {
                let old = previous[&object.object_id];
                assert_eq!(object.version, old.version, "a home keeps its version");
                assert_eq!(object.physical, old.physical, "a home never moves");
                overwritten += usize::from(object.record_bytes != old.record_bytes);
            }
            assert_eq!(
                overwritten, 2,
                "reads and polls must not rewrite the unmodified alias array"
            );
        }
        collect(&mut store)?;
        check(&mut store, instance, 41, 41)?;
        aliases.check(&mut store, instance, 41, 41)?;
    }
    let (mut store, instance) = open(directory.path(), false)?;
    check(&mut store, instance, 41, 41)
}

#[test]
fn raw_reference_and_precast_permission_survive_integer_only_backedges() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(directory.path(), true)?;
    let aliases = Aliases::capture(&mut store, instance)?;
    let integers =
        instance.get_typed_func::<i32, (i32, i32, i32, i32)>(&mut store, "integer_backedges")?;
    for count in [1, 65, 4097] {
        assert_eq!(
            integers.call(&mut store, count)?,
            (10, 10, 1, count * (count - 1) / 2)
        );
    }
    collect(&mut store)?;
    aliases.check(&mut store, instance, 10, 20)?;
    write(&mut store, instance, 23)?;
    assert_eq!(
        integers.call(&mut store, 4097)?,
        (23, 23, 1, 4097 * 4096 / 2)
    );
    collect(&mut store)?;
    check(&mut store, instance, 23, 23)
}

#[test]
fn normal_return_trap_and_explicit_abort_leave_gc_and_reopen_usable() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    {
        let (mut store, instance) = open(directory.path(), true)?;
        let aliases = Aliases::capture(&mut store, instance)?;
        write(&mut store, instance, 41)?;
        collect(&mut store)?;
        aliases.check(&mut store, instance, 41, 41)?;
        let trapped = instance
            .get_typed_func::<i32, ()>(&mut store, "trap_after_update")?
            .call(&mut store, 99)
            .unwrap_err();
        assert_eq!(
            trapped.downcast_ref::<Trap>(),
            Some(&Trap::UnreachableCodeReached)
        );
        check(&mut store, instance, 41, 41)?;
        collect(&mut store)?;
        aliases.check(&mut store, instance, 41, 41)?;
        assert_eq!(
            instance
                .get_typed_func::<i32, i32>(&mut store, "abort_after_update")?
                .call(&mut store, 100)?,
            7
        );
        collect(&mut store)?;
        check(&mut store, instance, 41, 41)?;
        aliases.check(&mut store, instance, 41, 41)?;
    }
    {
        let (mut store, instance) = open(directory.path(), false)?;
        check(&mut store, instance, 41, 41)?;
        write(&mut store, instance, 42)?;
        collect(&mut store)?;
    }
    let (mut store, instance) = open(directory.path(), false)?;
    check(&mut store, instance, 42, 42)
}

#[test]
fn host_root_capture_nested_wasm_and_host_gc_preserve_outer_reference_abi() -> wasmtime::Result<()>
{
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(directory.path(), true)?;
    let roundtrip =
        instance.get_typed_func::<i32, (i32, i32, i32, i32)>(&mut store, "host_roundtrip")?;
    assert_eq!(roundtrip.call(&mut store, 257)?, (10, 10, 20, 1));
    assert_eq!(store.data().observations, vec![(10, 1, 1)]);
    let captured = store.data().captured.as_ref().unwrap().clone();
    collect(&mut store)?;
    write(&mut store, instance, 24)?;
    assert_eq!(roundtrip.call(&mut store, 257)?, (24, 24, 24, 1));
    assert_eq!(store.data().observations, vec![(10, 1, 1), (24, 1, 1)]);
    let read =
        instance.get_typed_func::<TransactionAnyRef, (i32, i32, i32)>(&mut store, "read_alias")?;
    let mut roots = RootScope::new(&mut store);
    let old_alias = captured.to_rooted(&mut roots)?;
    assert_eq!(read.call(&mut roots, old_alias)?, (24, 1, 1));
    drop(roots);
    collect(&mut store)?;
    check(&mut store, instance, 24, 24)
}

#[cfg(feature = "transaction-mvcc")]
#[test]
fn host_handoff_preserves_old_snapshot_while_other_store_appends_versions() -> wasmtime::Result<()>
{
    use std::sync::{Arc, Mutex};
    use wasmtime::_internal::transaction_persistence::{
        SharedTransactionRegionRuntimeForTest, adopt_shared_runtime_for_test,
        bind_shared_transaction_globals_for_test, create_shared_file_backed_runtime_for_test,
        module_fingerprint_bytes_for_test,
        register_module_defined_durable_func_refs_with_fingerprint_for_test,
    };
    use wasmtime::TransactionModuleNamespace;

    fn instantiate<T: 'static>(
        store: &mut Store<T>,
        module: &Module,
        runtime: &SharedTransactionRegionRuntimeForTest,
        fingerprint: u64,
        callback: Func,
    ) -> wasmtime::Result<Instance> {
        adopt_shared_runtime_for_test(store, runtime)?;
        let instance = Instance::new_with_transaction_module_namespace(
            &mut *store,
            module,
            &[callback.into()],
            TransactionModuleNamespace::new(fingerprint),
        )?;
        register_module_defined_durable_func_refs_with_fingerprint_for_test(
            store,
            &instance,
            fingerprint,
        )?;
        bind_shared_transaction_globals_for_test(store, &instance)?;
        Ok(instance)
    }

    let directory = tempfile::tempdir()?;
    let runtime = create_shared_file_backed_runtime_for_test(
        directory.path().join("memory"),
        directory.path().join("log"),
        64,
    )?;
    let engine = engine()?;
    let bytes = wat::parse_str(GRAPH)?;
    let fingerprint = module_fingerprint_bytes_for_test(&bytes);
    let module = Module::new(&engine, &bytes)?;
    let mut writer_store = Store::new(&engine, ());
    let noop = Func::wrap(&mut writer_store, |_reference: TransactionAnyRef| {});
    let writer_instance = instantiate(&mut writer_store, &module, &runtime, fingerprint, noop)?;
    writer_instance
        .get_typed_func::<(), ()>(&mut writer_store, "initialize")?
        .call(&mut writer_store, ())?;
    let write = writer_instance.get_typed_func::<i32, (i32, i32)>(&mut writer_store, "write")?;
    let writer = Arc::new(Mutex::new((writer_store, write)));
    let writer_for_callback = writer.clone();
    let mut reader_store = Store::new(&engine, HostState::default());
    let callback = Func::wrap(
        &mut reader_store,
        move |caller: Caller<'_, HostState>,
              reference: TransactionAnyRef|
              -> wasmtime::Result<()> {
            std::thread::scope(|scope| {
                scope
                    .spawn(|| -> wasmtime::Result<()> {
                        let mut writer = writer_for_callback.lock().unwrap();
                        let (store, write) = &mut *writer;
                        for value in [30, 31] {
                            assert_eq!(write.call(&mut *store, value)?, (value, value));
                        }
                        Ok(())
                    })
                    .join()
                    .unwrap()
            })?;
            // Reentrant reads stay on the reader's existing transaction, while
            // the independent writer runs on its own thread/TLS owner.
            observe(caller, reference)
        },
    );
    let instance = instantiate(&mut reader_store, &module, &runtime, fingerprint, callback)?;
    assert_eq!(
        instance
            .get_typed_func::<i32, (i32, i32, i32, i32)>(&mut reader_store, "host_roundtrip")?
            .call(&mut reader_store, 257)?,
        (10, 10, 20, 1)
    );
    assert_eq!(reader_store.data().observations, vec![(10, 1, 1)]);
    check(&mut reader_store, instance, 31, 31)?;
    let captured = reader_store.data().captured.as_ref().unwrap().clone();
    let read = instance
        .get_typed_func::<TransactionAnyRef, (i32, i32, i32)>(&mut reader_store, "read_alias")?;
    let mut roots = RootScope::new(&mut reader_store);
    let alias = captured.to_rooted(&mut roots)?;
    assert_eq!(read.call(&mut roots, alias)?, (31, 1, 1));
    // Neither GC nor relocation is requested while the old snapshot or the
    // second Store exists. This tests versions/identity, not mid-transaction GC.
    Ok(())
}
