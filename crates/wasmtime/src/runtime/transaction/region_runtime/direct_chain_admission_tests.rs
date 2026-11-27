//! Waiting publication owners must wake without dropping an uncertain owner.
use super::*;
use std::sync::mpsc;

#[test]
fn quarantined_chain_owner_cancels_an_already_waiting_store() -> Result<()> {
    let runtime = TransactionRegionRuntime::default();
    let _first = runtime.attach_store();
    let _second = runtime.attach_store();
    let owner = runtime.begin_direct_chain_publication(false)?;
    let (waiting_tx, waiting_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    runtime.lock_gc_state()?.direct_chain_waiting = Some(waiting_tx);
    let other = runtime.clone();
    let waiter = std::thread::spawn(move || {
        let result = other.begin_direct_chain_publication(false);
        done_tx
            .send(result.map(|_| ()).map_err(|e| e.to_string()))
            .unwrap();
    });
    waiting_rx.recv_timeout(super::TRANSACTION_TEST_GATE_TIMEOUT)?;
    assert!(done_rx.try_recv().is_err());
    runtime.quarantine_direct_chain_publications()?;
    let error = done_rx
        .recv_timeout(super::TRANSACTION_TEST_GATE_TIMEOUT)?
        .unwrap_err();
    assert!(error.contains("requires storage recovery"), "{error}");
    waiter.join().unwrap();
    let state = runtime.lock_gc_state()?;
    assert!(
        state.direct_chain_publication_active,
        "uncertain owner's guard is retained"
    );
    assert_eq!(
        state.user_commits(), 1,
        "waiter's user permit was released"
    );
    drop(state);
    assert!(runtime.begin_user_transaction_region().is_err());
    drop(owner);
    assert!(
        runtime.begin_user_transaction_region().is_err(),
        "dropping ownership is not recovery"
    );
    Ok(())
}
