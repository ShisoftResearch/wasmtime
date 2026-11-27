//! A partial TMemory write stages the whole granule image from a snapshot
//! taken before its write acquisition. Another Store's commit of the same
//! granule in that window must not be overwritten by the old bytes of the
//! rest of the granule: either the late writer's commit is refused, or the
//! other commit had to wait for it and both bytes survive.
//!
//! The window is safe because the snapshot registers the granule's read
//! version before it copies the bytes (`collect_tmemory_snapshot`), and every
//! policy either keeps that read locked (strict 2PL, wait-die, wound-wait)
//! or compares the recorded version at the write acquisition or at commit
//! (lock-based, no-wait-abort, optimistic validation, timestamp ordering);
//! MVCC certifies writes against the snapshot. Every build runs this test.
use super::*;
use crate::runtime::transaction::TransactionConcurrencyPolicy;
use crate::runtime::transaction::concurrency::{ConcurrencyControl, SelectedConcurrencyControl};
use crate::runtime::transaction::region_runtime::TransactionTestGate;
use crate::runtime::transaction::{SelectedVisibility, Visibility};

const KIND: TransactionConcurrencyPolicy = <SelectedConcurrencyControl as ConcurrencyControl>::KIND;

/// Whether the late writer's read of the granule (registered with its
/// snapshot) excludes the other Store's write: the other writer then waits,
/// dies or is refused instead of committing in the window.
fn reads_lock_the_granule() -> bool {
    !<SelectedVisibility as Visibility>::MULTIVERSION
        && matches!(
            KIND,
            TransactionConcurrencyPolicy::StrictTwoPhaseLocking
                | TransactionConcurrencyPolicy::WaitDie
                | TransactionConcurrencyPolicy::WoundWait
        )
}

/// Read/write conflicts, a wound, and MVCC certification failures.
fn is_conflict(error: &str) -> bool {
    error.contains("conflict")
}

/// Store A writes byte 1 of granule 0 and stages the granule from its
/// snapshot; Store B commits byte 0 of the same granule after that snapshot
/// and before A's write acquisition (`pause_before_next_tmemory_write_
/// acquisition_for_test`). B's committed byte must survive.
#[test]
#[cfg(all(unix, has_virtual_memory))]
fn tmemory_partial_write_keeps_a_commit_between_snapshot_and_acquisition() {
    use std::sync::Arc;
    use std::sync::mpsc;
    use std::time::Duration;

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
              (tfunc (export "write_x")
                (i32.tstore8 (i32.const 0) (i32.const 0xbb)))
              (tfunc (export "write_y") (result i32)
                (i32.tstore8 (i32.const 1) (i32.const 0xaa))
                ;; The next access flushes the pending store: snapshot,
                ;; (pause), write acquisition, staging.
                (i32.tload8_u (i32.const 1)))
              (tfunc (export "read") (result i32)
                (i32.tload (i32.const 0))))
        "#,
    );
    let make_store = || {
        let linker = crate::Linker::new(&engine);
        let mut store = crate::Store::new(&engine, ());
        store.set_transaction_region_runtime_for_test(runtime.clone());
        let instance = linker.instantiate(&mut store, &module).unwrap();
        (store, instance)
    };

    let (mut a_store, a_instance) = make_store();
    let write_y = a_instance
        .get_typed_func::<(), i32>(&mut a_store, "write_y")
        .unwrap();
    let (mut b_store, b_instance) = make_store();
    let write_x = b_instance
        .get_typed_func::<(), ()>(&mut b_store, "write_x")
        .unwrap();

    let gate = Arc::new(TransactionTestGate::new(1));
    a_store
        .transaction_state_mut()
        .pause_before_next_tmemory_write_acquisition_for_test(gate.clone());
    let (a_tx, a_rx) = mpsc::sync_channel(1);
    let a_writer = std::thread::spawn(move || {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let result = write_y
            .call(&mut a_store, ())
            .map_err(|error| format!("{error:#}"));
        a_tx.send(result).unwrap();
    });
    assert!(
        gate.wait_until_reached(Duration::from_secs(60)).unwrap(),
        "store A did not reach its write acquisition"
    );

    // A is paused between its snapshot and its write acquisition: B begins
    // after A (B is younger) and commits byte 0 of the same granule.
    let (b_tx, b_rx) = mpsc::sync_channel(1);
    let b_writer = std::thread::spawn(move || {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let result = write_x
            .call(&mut b_store, ())
            .map_err(|error| format!("{error:#}"));
        b_tx.send(result).unwrap();
    });
    // Under wound-wait B waits for A's read lock; release A after a while.
    let b_before_release = b_rx
        .recv_timeout(if reads_lock_the_granule() {
            Duration::from_secs(2)
        } else {
            Duration::from_secs(60)
        })
        .ok();
    let b_committed_in_window = matches!(b_before_release, Some(Ok(())));
    gate.release().unwrap();
    let a_outcome = a_rx.recv_timeout(Duration::from_secs(60)).unwrap();
    let b_outcome = match b_before_release {
        Some(outcome) => outcome,
        None => b_rx.recv_timeout(Duration::from_secs(60)).unwrap(),
    };
    a_writer.join().unwrap();
    b_writer.join().unwrap();
    let case = format!(
        "{KIND:?}, multiversion={}: A={a_outcome:?}, B={b_outcome:?}, \
         B committed while A was paused: {b_committed_in_window}",
        <SelectedVisibility as Visibility>::MULTIVERSION
    );
    eprintln!("tmemory_partial_write: {case}");

    if !reads_lock_the_granule() {
        // The window was exercised: B committed while A was paused.
        assert!(
            b_committed_in_window,
            "{case}: B must commit while A is paused"
        );
    } else {
        assert!(
            !b_committed_in_window,
            "{case}: A's read lock must keep B from committing in the window"
        );
    }
    for error in [a_outcome.as_ref().err(), b_outcome.as_ref().err()]
        .into_iter()
        .flatten()
    {
        assert!(is_conflict(error), "{case}: unexpected error {error}");
    }

    let (mut read_store, read_instance) = make_store();
    let value = read_instance
        .get_typed_func::<(), i32>(&mut read_store, "read")
        .unwrap()
        .call(&mut read_store, ())
        .unwrap();
    let (byte_x, byte_y) = (value & 0xff, (value >> 8) & 0xff);
    assert_eq!(
        byte_x,
        if b_outcome.is_ok() { 0xbb } else { 0 },
        "{case}: B's committed byte 0 was lost (memory word {value:#x})"
    );
    assert_eq!(
        byte_y,
        if a_outcome.is_ok() { 0xaa } else { 0 },
        "{case}: A's byte 1 (memory word {value:#x})"
    );
    if let Ok(read_back) = a_outcome {
        assert_eq!(read_back, 0xaa, "{case}: A reads its own write");
    }
    drop(read_store);
    clear_current_thread_transaction_for_test();
}
