//! Per-object direct-chain gates (`direct_object_gates`): `GateExclusive`
//! of `WriteSetChain.tla` and the exclusive parent of `GateProtocol.tla`.
use super::*;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::Duration;

fn object(index: u64) -> ObjectId {
    ObjectId {
        object_index: index,
    }
}

const TIMEOUT: Duration = crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT;

/// Disjoint write sets hold their gates at once; the shared holds are
/// counted and every gate is released on drop.
#[test]
fn disjoint_objects_hold_their_gates_at_once() -> Result<()> {
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let first = runtime.begin_direct_object_publication(&[object(1)])?;
    let second = runtime.begin_direct_object_publication(&[object(3), object(2)])?;
    assert!(runtime.direct_object_gate_held_for_test(object(1)));
    assert!(runtime.direct_object_gate_held_for_test(object(2)));
    assert!(runtime.direct_object_gate_held_for_test(object(3)));
    runtime.ensure_direct_chain_publication_admitted()?;
    assert_eq!(runtime.direct_chain_gate_counts_for_test()?, (0, 2, 2));
    assert_eq!(runtime.lock_gc_state()?.direct_chain_shared_holders, 2);
    drop(first);
    drop(second);
    assert!(!runtime.direct_object_gate_held_for_test(object(1)));
    assert!(!runtime.direct_object_gate_held_for_test(object(3)));
    assert_eq!(runtime.lock_gc_state()?.direct_chain_shared_holders, 0);
    assert!(runtime.ensure_direct_chain_publication_admitted().is_err());
    assert_eq!(runtime.lock_gc_state()?.user_commits(), 0);
    Ok(())
}

/// `GateExclusive`: a commit writing an object whose gate is held waits
/// until it is released, and keeps the gates it took before waiting.
#[test]
fn an_overlapping_write_set_waits_for_the_shared_object() -> Result<()> {
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let holder = runtime.begin_direct_object_publication(&[object(1), object(2)])?;
    let (waiting_tx, waiting_rx) = mpsc::channel();
    runtime.set_direct_object_gate_waiting_for_test(waiting_tx);
    let (done_tx, done_rx) = mpsc::channel();
    let other = runtime.clone();
    let worker = std::thread::spawn(move || {
        let guard = other.begin_direct_object_publication(&[object(3), object(2)]);
        done_tx.send(guard.is_ok()).unwrap();
        guard
    });
    assert_eq!(waiting_rx.recv_timeout(TIMEOUT)?, object(2));
    assert!(done_rx.try_recv().is_err());
    // Ascending order: object 2 is taken before 3, so 3 is still free.
    assert!(!runtime.direct_object_gate_held_for_test(object(3)));
    drop(holder);
    assert!(done_rx.recv_timeout(TIMEOUT)?);
    let guard = worker.join().unwrap()?;
    assert!(runtime.direct_object_gate_held_for_test(object(2)));
    assert!(runtime.direct_object_gate_held_for_test(object(3)));
    assert!(!runtime.direct_object_gate_held_for_test(object(1)));
    drop(guard);
    Ok(())
}

/// The exclusive form waits for every per-object holder, and per-object
/// holders arriving while it waits queue behind it (no starvation); each
/// excludes the other.
#[test]
fn the_exclusive_gate_excludes_per_object_holders_both_ways() -> Result<()> {
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let holder = runtime.begin_direct_object_publication(&[object(1)])?;
    let (waiting_tx, waiting_rx) = mpsc::channel();
    runtime.lock_gc_state()?.direct_chain_waiting = Some(waiting_tx);
    let (exclusive_tx, exclusive_rx) = mpsc::channel();
    let other = runtime.clone();
    let exclusive = std::thread::spawn(move || {
        let guard = other.begin_direct_chain_publication(false).unwrap();
        exclusive_tx.send(()).unwrap();
        guard
    });
    waiting_rx.recv_timeout(TIMEOUT)?;
    assert_eq!(runtime.lock_gc_state()?.direct_chain_exclusive_waiting, 1);
    let (late_tx, late_rx) = mpsc::channel();
    let other = runtime.clone();
    let late = std::thread::spawn(move || {
        let guard = other.begin_direct_object_publication(&[object(2)]).unwrap();
        late_tx.send(()).unwrap();
        guard
    });
    assert!(late_rx.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(exclusive_rx.try_recv().is_err());
    drop(holder);
    exclusive_rx.recv_timeout(TIMEOUT)?;
    let exclusive = exclusive.join().unwrap();
    assert!(late_rx.recv_timeout(Duration::from_millis(200)).is_err());
    {
        let state = runtime.lock_gc_state()?;
        assert!(state.direct_chain_publication_active);
        assert_eq!(state.direct_chain_shared_holders, 0);
    }
    drop(exclusive);
    late_rx.recv_timeout(TIMEOUT)?;
    let late = late.join().unwrap();
    assert!(!runtime.lock_gc_state()?.direct_chain_publication_active);
    drop(late);
    assert_eq!(runtime.direct_chain_gate_counts_for_test()?, (1, 2, 1));
    Ok(())
}

/// Quarantine wakes a commit waiting for an object gate with an error, as
/// it wakes waiters of the region-wide gate, and keeps the uncertain owner's
/// gates and permit; recovery installation would refuse to run until that
/// owner's shared hold is gone.
#[test]
fn quarantine_cancels_object_gate_waiters_and_retains_the_owner() -> Result<()> {
    let runtime = TransactionRegionRuntime::default();
    let _first = runtime.attach_store();
    let _second = runtime.attach_store();
    let owner = runtime.begin_direct_object_publication(&[object(5)])?;
    let (waiting_tx, waiting_rx) = mpsc::channel();
    runtime.set_direct_object_gate_waiting_for_test(waiting_tx);
    let (done_tx, done_rx) = mpsc::channel();
    let other = runtime.clone();
    let waiter = std::thread::spawn(move || {
        let result = other.begin_direct_object_publication(&[object(4), object(5)]);
        done_tx
            .send(result.map(|_| ()).map_err(|e| e.to_string()))
            .unwrap();
    });
    assert_eq!(waiting_rx.recv_timeout(TIMEOUT)?, object(5));
    runtime.quarantine_direct_chain_publications()?;
    let error = done_rx.recv_timeout(TIMEOUT)?.unwrap_err();
    assert!(error.contains("requires storage recovery"), "{error}");
    waiter.join().unwrap();
    // The waiter released the gate it had taken (4) and its shared hold.
    assert!(!runtime.direct_object_gate_held_for_test(object(4)));
    assert!(runtime.direct_object_gate_held_for_test(object(5)));
    {
        let state = runtime.lock_gc_state()?;
        assert_eq!(state.direct_chain_shared_holders, 1);
        assert_eq!(state.user_commits(), 1, "waiter's user permit was released");
    }
    assert!(runtime.begin_user_transaction_region().is_err());
    assert!(runtime.begin_direct_object_publication(&[object(9)]).is_err());
    drop(owner);
    assert_eq!(runtime.lock_gc_state()?.direct_chain_shared_holders, 0);
    assert!(
        runtime.begin_user_transaction_region().is_err(),
        "dropping ownership is not recovery"
    );
    Ok(())
}

/// Stress of `GateExclusive` and deadlock freedom: workers take random,
/// unordered, overlapping write sets over a few objects (and now and then
/// the exclusive gate); no two holders ever own one object, no holder
/// coexists with the exclusive owner, and every worker finishes.
#[test]
fn overlapping_write_sets_never_share_a_gate_or_deadlock() -> Result<()> {
    const OBJECTS: usize = 5;
    const WORKERS: u64 = 8;
    const ROUNDS: u64 = 400;
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let owned = Arc::new((0..OBJECTS).map(|_| AtomicBool::new(false)).collect::<Vec<_>>());
    let exclusive_owned = Arc::new(AtomicBool::new(false));
    let shared_live = Arc::new(AtomicU64::new(0));
    let workers = (0..WORKERS)
        .map(|worker| {
            let (runtime, owned, exclusive_owned, shared_live) = (
                runtime.clone(),
                owned.clone(),
                exclusive_owned.clone(),
                shared_live.clone(),
            );
            std::thread::spawn(move || -> Result<()> {
                let mut seed = worker.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
                let mut next = || {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed
                };
                for round in 0..ROUNDS {
                    if (worker + round) % 37 == 0 {
                        let guard = runtime.begin_direct_chain_publication(false)?;
                        assert!(!exclusive_owned.swap(true, Ordering::SeqCst));
                        assert_eq!(shared_live.load(Ordering::SeqCst), 0);
                        std::thread::yield_now();
                        exclusive_owned.store(false, Ordering::SeqCst);
                        drop(guard);
                        continue;
                    }
                    // Unordered, possibly repeated objects: the gate sorts.
                    let set = (0..1 + next() % 3)
                        .map(|_| object(next() % OBJECTS as u64))
                        .collect::<Vec<_>>();
                    let guard = runtime.begin_direct_object_publication(&set)?;
                    shared_live.fetch_add(1, Ordering::SeqCst);
                    assert!(!exclusive_owned.load(Ordering::SeqCst));
                    let mut mine = set.iter().map(|o| o.object_index as usize).collect::<Vec<_>>();
                    mine.sort_unstable();
                    mine.dedup();
                    for &index in &mine {
                        assert!(
                            !owned[index].swap(true, Ordering::SeqCst),
                            "two holders own object {index}"
                        );
                    }
                    if round % 4 == 0 {
                        std::thread::yield_now();
                    }
                    for &index in &mine {
                        owned[index].store(false, Ordering::SeqCst);
                    }
                    shared_live.fetch_sub(1, Ordering::SeqCst);
                    drop(guard);
                }
                Ok(())
            })
        })
        .collect::<Vec<_>>();
    for worker in workers {
        worker.join().unwrap()?;
    }
    let (exclusive, objects, max_shared) = runtime.direct_chain_gate_counts_for_test()?;
    assert!(exclusive > 0 && objects > 0);
    assert!(max_shared > 1, "per-object holders never overlapped");
    let state = runtime.lock_gc_state()?;
    assert_eq!(state.direct_chain_shared_holders, 0);
    assert_eq!(state.direct_chain_exclusive_waiting, 0);
    assert!(!state.direct_chain_publication_active);
    Ok(())
}
