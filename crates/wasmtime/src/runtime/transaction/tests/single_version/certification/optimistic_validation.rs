use super::*;

#[test]
#[cfg(all(unix, has_virtual_memory))]
fn optimistic_validation_disjoint_tfunc_commits_overlap_certification() {
    use std::sync::Arc;

    clear_current_thread_transaction_for_test();
    let dir = tempfile::tempdir().unwrap();
    let runtime = TransactionRegionRuntime::create_file_backed_for_test(
        &dir.path().join("tmemory.bin"),
        &dir.path().join("tx-log.bin"),
        64,
    )
    .unwrap();
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "write_a")
                (i64.tstore (i32.const 0) (i64.const 11)))
              (tfunc (export "write_b")
                (i64.tstore (i32.const 64) (i64.const 22))))
        "#,
    );

    let mut a_store = crate::Store::new(&engine, ());
    a_store.set_transaction_region_runtime_for_test(runtime.clone());
    let a_instance = crate::Instance::new(&mut a_store, &module, &[]).unwrap();
    let write_a = a_instance
        .get_typed_func::<(), ()>(&mut a_store, "write_a")
        .unwrap();
    let mut b_store = crate::Store::new(&engine, ());
    b_store.set_transaction_region_runtime_for_test(runtime.clone());
    let b_instance = crate::Instance::new(&mut b_store, &module, &[]).unwrap();
    let write_b = b_instance
        .get_typed_func::<(), ()>(&mut b_store, "write_b")
        .unwrap();

    let gate = Arc::new(super::super::super::super::region_runtime::TransactionTestGate::new(2));
    runtime
        .set_optimistic_certification_gate_for_test(Some(gate.clone()))
        .unwrap();
    let a_writer = std::thread::spawn(move || {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        write_a
            .call(&mut a_store, ())
            .map_err(|error| format!("{error:#}"))
    });
    let b_writer = std::thread::spawn(move || {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        write_b
            .call(&mut b_store, ())
            .map_err(|error| format!("{error:#}"))
    });

    let reached = gate
        .wait_until_reached(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)
        .unwrap();
    if !reached {
        gate.release().unwrap();
        let outcomes = [a_writer.join().unwrap(), b_writer.join().unwrap()];
        panic!("disjoint commits did not both reach certification: {outcomes:?}");
    }
    assert_eq!(
        runtime.optimistic_certification_counts_for_test().unwrap(),
        (2, 2)
    );
    gate.release().unwrap();
    let outcomes = [a_writer.join().unwrap(), b_writer.join().unwrap()];
    runtime
        .set_optimistic_certification_gate_for_test(None)
        .unwrap();

    assert!(
        outcomes.iter().all(std::result::Result::is_ok),
        "disjoint certified commits conflicted: {outcomes:?}"
    );
    assert_eq!(
        runtime.optimistic_certification_counts_for_test().unwrap(),
        (2, 0)
    );
    single_version_certification_assert_runtime_quiescent(&runtime);
    clear_current_thread_transaction_for_test();
}

#[test]
fn optimistic_validation_certification_version_mismatch_cleans_lifecycle() -> Result<()> {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let mut state = TransactionState::default();
    let transaction = state.begin_with_region_runtime(&runtime)?;
    let granule = GranuleId::TMemory {
        instance: None,
        memory_index: 0,
        granule_index: 7,
    };
    state.acquire_granule_read(granule, 0)?;
    let certification = state.acquire_active_optimistic_certification()?;
    assert_eq!(runtime.optimistic_certification_counts_for_test()?, (1, 1));

    runtime.bump_versioned_granules([granule])?;
    let error = state.validate_active_read(granule, 0).unwrap_err();
    assert!(
        error.to_string().contains("transaction read conflict"),
        "{error:?}"
    );
    assert!(!runtime.transaction_is_terminal_commit_for_test(transaction)?);
    state.abort()?;
    drop(certification);

    assert!(state.active_transaction().is_none());
    assert!(state.selected_visibility.is_none());
    assert!(state.visibility_snapshot.is_none());
    assert!(state.suspended.is_empty());
    assert!(!state.terminal_commit_active);
    assert_eq!(runtime.optimistic_certification_counts_for_test()?, (1, 0));
    single_version_certification_assert_runtime_quiescent(&runtime);
    clear_current_thread_transaction_for_test();
    Ok(())
}

#[test]
fn optimistic_validation_single_version_keeps_execution_time_version_checks() {
    let transaction = TransactionId::from_raw(1);
    let read_granule = single_version_certification_granule_for_test(0);
    let write_granule = single_version_certification_granule_for_test(1);
    let mut read_policy = OptimisticValidation::default();
    read_policy
        .record_read(transaction, read_granule, 5)
        .unwrap();
    let read_error = read_policy
        .record_read(transaction, read_granule, 6)
        .unwrap_err();
    assert!(
        read_error
            .to_string()
            .contains("optimistic read version changed"),
        "{read_error:?}"
    );

    let mut write_policy = OptimisticValidation::default();
    write_policy
        .acquire_write(transaction, write_granule, 7)
        .unwrap();
    let write_error = write_policy
        .acquire_write(transaction, write_granule, 8)
        .unwrap_err();
    assert!(
        write_error
            .to_string()
            .contains("optimistic write version changed"),
        "{write_error:?}"
    );
}
