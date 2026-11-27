use super::*;

use super::super::super::concurrency::CertificationMode;
use super::super::super::concurrency::OptimisticCertificationAuthority;
use super::super::super::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT;

#[test]
#[cfg(all(unix, has_virtual_memory))]
fn single_version_tfunc_certification_prevents_write_skew() {
    use std::sync::Arc;
    use std::sync::mpsc;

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
              (import "host" "sync" (tfunc $sync))
              (tmemory 1)
              (tfunc (export "init")
                (i64.tstore (i32.const 0) (i64.const 1))
                (i64.tstore (i32.const 64) (i64.const 1)))
              (tfunc (export "write_skew_a")
                (local $b i64)
                (local.set $b (i64.tload (i32.const 64)))
                (tcall $sync)
                (if (i64.eq (local.get $b) (i64.const 1))
                  (then (i64.tstore (i32.const 0) (i64.const 0)))))
              (tfunc (export "write_skew_b")
                (local $a i64)
                (local.set $a (i64.tload (i32.const 0)))
                (tcall $sync)
                (if (i64.eq (local.get $a) (i64.const 1))
                  (then (i64.tstore (i32.const 64) (i64.const 0)))))
              (tfunc (export "read") (result i64 i64)
                (i64.tload (i32.const 0))
                (i64.tload (i32.const 64))))
        "#,
    );

    let mut init_linker = crate::Linker::new(&engine);
    init_linker.func_wrap("host", "sync", || Ok(())).unwrap();
    let mut init_store = crate::Store::new(&engine, ());
    init_store.set_transaction_region_runtime_for_test(runtime.clone());
    let init_instance = init_linker.instantiate(&mut init_store, &module).unwrap();
    init_instance
        .get_typed_func::<(), ()>(&mut init_store, "init")
        .unwrap()
        .call(&mut init_store, ())
        .unwrap();
    drop(init_store);

    let gate = Arc::new(super::super::super::region_runtime::TransactionTestGate::new(2));
    let make_store = |gate: Arc<super::super::super::region_runtime::TransactionTestGate>| {
        let mut linker = crate::Linker::new(&engine);
        linker
            .func_wrap("host", "sync", move || gate.wait())
            .unwrap();
        let mut store = crate::Store::new(&engine, ());
        store.set_transaction_region_runtime_for_test(runtime.clone());
        let instance = linker.instantiate(&mut store, &module).unwrap();
        (store, instance)
    };
    let (mut a_store, a_instance) = make_store(gate.clone());
    let write_a = a_instance
        .get_typed_func::<(), ()>(&mut a_store, "write_skew_a")
        .unwrap();
    let (mut b_store, b_instance) = make_store(gate.clone());
    let write_b = b_instance
        .get_typed_func::<(), ()>(&mut b_store, "write_skew_b")
        .unwrap();

    let (outcome_tx, outcome_rx) = mpsc::sync_channel(2);
    let a_outcome_tx = outcome_tx.clone();
    let a_writer = std::thread::spawn(move || {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let result = write_a
            .call(&mut a_store, ())
            .map_err(|error| format!("{error:#}"));
        a_outcome_tx.send(result).unwrap();
    });
    let b_writer = std::thread::spawn(move || {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let result = write_b
            .call(&mut b_store, ())
            .map_err(|error| format!("{error:#}"));
        outcome_tx.send(result).unwrap();
    });

    // Each worker runs a file-backed commit, which a loaded host can delay by
    // seconds (5 s bounds failed): the bounds only turn a hang into a failure.
    let reached = gate
        .wait_until_reached(TRANSACTION_TEST_GATE_TIMEOUT)
        .unwrap();
    gate.release().unwrap();
    assert!(reached, "write-skew read gate did not reach both workers");
    let outcomes = [
        outcome_rx
            .recv_timeout(TRANSACTION_TEST_GATE_TIMEOUT)
            .unwrap(),
        outcome_rx
            .recv_timeout(TRANSACTION_TEST_GATE_TIMEOUT)
            .unwrap(),
    ];
    a_writer.join().unwrap();
    b_writer.join().unwrap();
    let conflict_count = outcomes.iter().filter(|outcome| outcome.is_err()).count();
    assert!(
        outcomes
            .iter()
            .filter_map(|outcome| outcome.as_ref().err())
            .all(|error| error.contains("transaction read conflict")
                || error.contains("transaction write conflict")
                // Wound-wait: the younger transaction is wounded.
                || (super::super::super::concurrency::SELECTED_POLICY_WAITS
                    && error.contains("transaction was conflict-aborted"))),
        "unexpected write-skew outcomes: {outcomes:?}"
    );

    let mut read_linker = crate::Linker::new(&engine);
    read_linker.func_wrap("host", "sync", || Ok(())).unwrap();
    let mut read_store = crate::Store::new(&engine, ());
    read_store.set_transaction_region_runtime_for_test(runtime.clone());
    let read_instance = read_linker.instantiate(&mut read_store, &module).unwrap();
    let (a, b) = read_instance
        .get_typed_func::<(), (i64, i64)>(&mut read_store, "read")
        .unwrap()
        .call(&mut read_store, ())
        .unwrap();
    assert!(
        a + b >= 1,
        "single-version write skew violated A + B >= 1: A={a}, B={b}"
    );
    assert!(
        conflict_count >= 1,
        "write-skew schedule committed both transactions: {outcomes:?}"
    );
    single_version_certification_assert_runtime_quiescent(&runtime);
    clear_current_thread_transaction_for_test();
}

#[test]
fn optimistic_certification_disjoint_permits_coexist() -> Result<()> {
    let authority = Arc::new(OptimisticCertificationAuthority::default());
    let first = single_version_certification_granule_for_test(10);
    let second = single_version_certification_granule_for_test(11);
    let first_permit = authority.acquire(
        TransactionId::from_raw(1),
        &BTreeSet::from([first]),
        &BTreeSet::from([first]),
    )?;
    let second_permit = authority.acquire(
        TransactionId::from_raw(2),
        &BTreeSet::from([second]),
        &BTreeSet::from([second]),
    )?;
    assert_eq!(authority.lifecycle_counts_for_test()?, (2, 2));
    drop((first_permit, second_permit));
    assert_eq!(authority.lifecycle_counts_for_test()?, (2, 0));
    Ok(())
}

#[test]
fn optimistic_certification_write_skew_sets_block_atomically() -> Result<()> {
    let authority = Arc::new(OptimisticCertificationAuthority::default());
    let a = single_version_certification_granule_for_test(20);
    let b = single_version_certification_granule_for_test(21);
    let first = authority.acquire(
        TransactionId::from_raw(1),
        &BTreeSet::from([a, b]),
        &BTreeSet::from([a]),
    )?;
    let waiting_authority = authority.clone();
    let waiter = std::thread::Builder::new()
        .name("optimistic-certification-write-skew".into())
        .spawn(move || {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            waiting_authority.acquire(
                TransactionId::from_raw(2),
                &BTreeSet::from([a, b]),
                &BTreeSet::from([b]),
            )
        })?;

    assert!(
        authority.wait_until_blocked_for_test(
            TransactionId::from_raw(2),
            TRANSACTION_TEST_GATE_TIMEOUT
        )?
    );
    drop(first);
    let second = waiter
        .join()
        .map_err(|_| crate::format_err!("optimistic certification worker panicked"))??;
    assert_eq!(
        second.reservations_for_test(),
        &[
            (a, CertificationMode::Shared),
            (b, CertificationMode::Exclusive),
        ]
    );
    Ok(())
}

fn single_version_certification_granule_for_test(granule_index: u64) -> GranuleId {
    GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index,
    }
}

#[cfg(feature = "transaction-cc-optimistic-validation")]
mod optimistic_validation;
#[cfg(not(any(feature = "transaction-cc-wait-die", feature = "transaction-cc-wound-wait")))]
mod unlocked_reads;
