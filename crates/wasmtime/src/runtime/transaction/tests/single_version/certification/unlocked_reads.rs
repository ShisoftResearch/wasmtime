use super::*;

#[test]
#[cfg(all(unix, has_virtual_memory))]
fn single_version_tblock_commit_conflicts_route_all_exits_to_handler() {
    use std::sync::Arc;
    use std::sync::mpsc;

    fn run(exit_name: &str, exit: &str) {
        clear_current_thread_transaction_for_test();
        let dir = tempfile::tempdir().unwrap();
        let runtime = TransactionRegionRuntime::create_file_backed_for_test(
            &dir.path().join("tmemory.bin"),
            &dir.path().join("tx-log.bin"),
            64,
        )
        .unwrap();
        let engine = crate::Engine::default();
        // Timestamp ordering must acquire both writes before the newer reader
        // runs. Otherwise it correctly rejects the older writer at tstore,
        // never exercising the selected exit's commit-conflict handler.
        let sync_before_write = if matches!(
            <crate::runtime::transaction::concurrency::SelectedConcurrencyControl as crate::runtime::transaction::concurrency::ConcurrencyControl>::KIND,
            crate::runtime::transaction::TransactionConcurrencyPolicy::TimestampOrdering
        ) {
            ""
        } else {
            "(tcall $sync)"
        };
        let sync_after_write = if matches!(
            <crate::runtime::transaction::concurrency::SelectedConcurrencyControl as crate::runtime::transaction::concurrency::ConcurrencyControl>::KIND,
            crate::runtime::transaction::TransactionConcurrencyPolicy::TimestampOrdering
        ) {
            "(tcall $sync)"
        } else {
            ""
        };
        let module = transaction_test_module(
            &engine,
            &format!(
                r#"
                    (module
                      (import "host" "sync" (tfunc $sync))
                      (tmemory 1)
                      (func (export "conflict-a") (result i32)
                        (local $seen i64)
                        (tblock $done (result i32)
                          ((local.set $seen (i64.tload (i32.const 64)))
                           {sync_before_write}
                           (i64.tstore
                             (i32.const 0)
                             (i64.add (local.get $seen) (i64.const 1)))
                           {sync_after_write}
                           {exit})
                          (else)))
                      (func (export "conflict-b") (result i32)
                        (local $seen i64)
                        (tblock $done (result i32)
                          ((local.set $seen (i64.tload (i32.const 0)))
                           {sync_before_write}
                           (i64.tstore
                             (i32.const 64)
                             (i64.add (local.get $seen) (i64.const 1)))
                           {sync_after_write}
                           {exit})
                          (else))))
                "#,
            ),
        );

        let read_gate = Arc::new(super::super::super::super::region_runtime::TransactionTestGate::new(2));
        let second_exit_gate = Arc::new(super::super::super::super::region_runtime::TransactionTestGate::new(1));

        let mut first_linker = crate::Linker::new(&engine);
        let first_read_gate = read_gate.clone();
        first_linker
            .func_wrap("host", "sync", move || first_read_gate.wait())
            .unwrap();
        let mut first_store = crate::Store::new(&engine, ());
        first_store.set_transaction_region_runtime_for_test(runtime.clone());
        let first_instance = first_linker.instantiate(&mut first_store, &module).unwrap();
        let first = first_instance
            .get_typed_func::<(), i32>(&mut first_store, "conflict-a")
            .unwrap();

        let (second_started_tx, second_started_rx) = mpsc::sync_channel(1);
        let mut second_linker = crate::Linker::new(&engine);
        let second_read_gate = read_gate.clone();
        let second_worker_exit_gate = second_exit_gate.clone();
        second_linker
            .func_wrap("host", "sync", move || {
                second_started_tx.send(()).unwrap();
                second_read_gate.wait()?;
                second_worker_exit_gate.wait()
            })
            .unwrap();
        let mut second_store = crate::Store::new(&engine, ());
        second_store.set_transaction_region_runtime_for_test(runtime.clone());
        let second_instance = second_linker
            .instantiate(&mut second_store, &module)
            .unwrap();
        let second = second_instance
            .get_typed_func::<(), i32>(&mut second_store, "conflict-b")
            .unwrap();

        let (outcome_tx, outcome_rx) = mpsc::sync_channel(2);
        let first_outcome_tx = outcome_tx.clone();
        let second_worker = std::thread::spawn(move || {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            outcome_tx
                .send(
                    second
                        .call(&mut second_store, ())
                        .map_err(|error| format!("{error:#}")),
                )
                .unwrap();
        });

        // Start the second transaction first so the committing first worker is
        // newer. This makes timestamp ordering deterministic across all exits.
        second_started_rx
            .recv_timeout(super::super::super::super::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT)
            .unwrap();
        let first_worker = std::thread::spawn(move || {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            first_outcome_tx
                .send(
                    first
                        .call(&mut first_store, ())
                        .map_err(|error| format!("{error:#}")),
                )
                .unwrap();
        });

        assert!(
            read_gate
                .wait_until_reached(super::super::super::super::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT)
                .unwrap(),
            "{exit_name}: tblock conflict gate did not reach both workers"
        );
        read_gate.release().unwrap();
        let first_outcome = outcome_rx.recv_timeout(super::super::super::super::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT).unwrap();
        assert_eq!(first_outcome, Ok(1), "{exit_name}");
        assert!(
            second_exit_gate
                .wait_until_reached(super::super::super::super::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT)
                .unwrap(),
            "{exit_name}: second tblock worker did not reach its exit gate"
        );
        second_exit_gate.release().unwrap();
        let second_outcome = outcome_rx.recv_timeout(super::super::super::super::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT).unwrap();
        first_worker.join().unwrap();
        second_worker.join().unwrap();

        assert_eq!(
            second_outcome,
            Ok(0),
            "{exit_name}: tblock commit conflict trapped instead of running its handler"
        );
        single_version_certification_assert_runtime_quiescent(&runtime);
        clear_current_thread_transaction_for_test();
    }

    for (exit_name, exit) in [
        ("fallthrough", "(i32.const 1)"),
        ("br", "(i32.const 1) (br $done)"),
        (
            "br_if",
            "(i32.const 1) (i32.const 1) (br_if $done) (unreachable)",
        ),
        ("br_table", "(i32.const 1) (i32.const 0) (br_table $done)"),
        ("return", "(i32.const 1) (return)"),
    ] {
        run(exit_name, exit);
    }
}

#[test]
fn changed_materialized_publication_invalidates_suspended_reader_version() -> Result<()> {
    clear_current_thread_transaction_for_test();
    let dir = tempfile::tempdir()?;
    let tx_log_path = dir.path().join("changed-materialized-publication.bin");
    let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64)?;
    let runtime = TransactionRegionRuntime::default();
    // A writer newer than the observer may acquire under timestamp ordering;
    // the suspended observer must then fail version validation after commit.
    let owner = TransactionId::from_raw(57);
    let observer = TransactionId::from_raw(56);
    let mut objects = ObjectTable::default();
    objects.set_shared_region_runtime(Some(runtime.clone()));
    let mut state = TransactionState::new_for_test_with_durable_log(owner, durable_log);
    state.set_shared_region_runtime(Some(runtime));

    let local = state.allocate_transaction_local_struct(vec![ObjectValue::I32(9)], None)?;
    let handle =
        state.transaction_ref_handle_for_object_id_avoiding(&mut objects, local, |_| false)?;
    state.materialize_transaction_local_objects_for_workspace_switch(&mut objects)?;
    let shared =
        objects.object_id_for_transaction_ref_handle(native_volatile_handle_for_test(handle))?;
    state.restore_transaction(None)?;

    state.enter_transaction(observer)?;
    state.acquire_tref_read_for_transaction_ref_handle(&mut objects, handle)?;
    state.restore_transaction(None)?;

    state.restore_transaction(Some(owner))?;
    state.acquire_tref_write_for_transaction_ref_handle(&mut objects, handle)?;
    state.stage_struct_field(&mut objects, shared, 0, ObjectValue::I32(17))?;
    state.stage_global_owned(None, 0, GlobalSnapshot::TxnRef(handle))?;
    commit_active_file_backed_publications_for_test(57, &mut objects, &mut state)?;

    state.restore_transaction(Some(observer))?;
    let error = state.validate_active_object_reads(&objects).unwrap_err();
    assert!(
        error.to_string().contains("transaction read conflict"),
        "{error:?}"
    );
    state.abort()?;
    clear_current_thread_transaction_for_test();
    Ok(())
}
