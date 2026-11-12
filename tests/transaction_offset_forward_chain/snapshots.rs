//! An actual native reader remains in its tfunc while a second Store commits.
use super::engine;
use std::sync::{Arc, Mutex};
use wasmtime::_internal::transaction_persistence::{
    SharedTransactionRegionRuntimeForTest, adopt_shared_runtime_for_test,
    bind_shared_transaction_globals_for_test, create_shared_file_backed_runtime_for_test,
    module_fingerprint_bytes_for_test,
    register_module_defined_durable_func_refs_with_fingerprint_for_test,
};
use wasmtime::{Func, Instance, Module, Store, TransactionModuleNamespace};

const WAT: &str = include_str!("snapshots.wat");

fn instantiate(
    store: &mut Store<()>,
    module: &Module,
    runtime: &SharedTransactionRegionRuntimeForTest,
    fingerprint: u64,
    advance: Func,
) -> wasmtime::Result<Instance> {
    adopt_shared_runtime_for_test(store, runtime)?;
    let instance = Instance::new_with_transaction_module_namespace(
        &mut *store,
        module,
        &[advance.into()],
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

#[test]
fn old_snapshot_reads_old_pair_after_two_native_commits_and_new_snapshot_reads_new_pair()
-> wasmtime::Result<()> {
    snapshot_survives_updates(&[20, 30])
}

#[test]
fn old_snapshot_preserves_history_after_sixty_four_commits_and_forward_shortening()
-> wasmtime::Result<()> {
    snapshot_survives_updates(&(20..84).collect::<Vec<_>>())
}

fn snapshot_survives_updates(values: &[i32]) -> wasmtime::Result<()> {
    let latest = *values.last().unwrap();
    let updates = values.to_vec();
    let directory = tempfile::tempdir()?;
    let runtime = create_shared_file_backed_runtime_for_test(
        directory.path().join("memory"),
        directory.path().join("log"),
        // The long-reader case retains 64 separately published struct/array
        // versions without GC. Give it the same 256 MiB capacity as the native
        // comparison harness; capacity exhaustion is a different test.
        512,
    )?;
    let engine = engine()?;
    let bytes = wat::parse_str(WAT)?;
    let fingerprint = module_fingerprint_bytes_for_test(&bytes);
    let module = Module::new(&engine, &bytes)?;
    let mut writer_store = Store::new(&engine, ());
    let noop = Func::wrap(&mut writer_store, || {});
    let writer_instance = instantiate(&mut writer_store, &module, &runtime, fingerprint, noop)?;
    writer_instance
        .get_typed_func::<(), ()>(&mut writer_store, "initialize")?
        .call(&mut writer_store, ())?;
    let write = writer_instance.get_typed_func::<i32, (i32, i32)>(&mut writer_store, "write")?;
    let writer = Arc::new(Mutex::new((writer_store, write)));

    let mut reader_store = Store::new(&engine, ());
    let writer_for_callback = writer.clone();
    let advance = Func::wrap(&mut reader_store, move || -> wasmtime::Result<()> {
        // A second Store's transaction runs on its own host thread. Reentrant
        // entry on this reader's thread would share its thread-local transaction
        // owner and would test a different, unsupported nesting contract.
        std::thread::scope(|scope| {
            scope
                .spawn(|| -> wasmtime::Result<()> {
                    let mut writer = writer_for_callback.lock().unwrap();
                    let (store, write) = &mut *writer;
                    for &value in &updates {
                        assert_eq!(write.call(&mut *store, value)?, (value, value));
                    }
                    Ok(())
                })
                .join()
                .unwrap()
        })
    });
    let reader = instantiate(&mut reader_store, &module, &runtime, fingerprint, advance)?;
    assert_eq!(
        reader
            .get_typed_func::<(), (i32, i32, i32, i32)>(&mut reader_store, "old_snapshot")?
            .call(&mut reader_store, ())?,
        (10, 10, 10, 10),
        "captured native aliases must retain the reader's snapshot across every commit"
    );
    assert_eq!(
        reader
            .get_typed_func::<(), (i32, i32)>(&mut reader_store, "read")?
            .call(&mut reader_store, ())?,
        (latest, latest),
        "a fresh transaction must see the complete newest pair"
    );
    // No GC or moving operation is attempted with the old snapshot active.
    Ok(())
}
