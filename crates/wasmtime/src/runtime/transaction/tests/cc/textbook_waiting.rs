use super::*;

#[test]
fn two_stores_conflict_on_same_persistent_object_write_with_older_requester() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let tx_log_path = dir
        .path()
        .join("two-store-persistent-object-write-older-requester.bin");
    let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64)?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();

    let mut publisher_objects = ObjectTable::default();
    let object = publisher_objects
        .allocate_persistent_struct_for_gc_ref(0x7153, vec![ObjectValue::I32(1)])?;
    let mut publisher_state = TransactionState::new_for_test_with_durable_log(
        TransactionId::from_raw(0x718),
        durable_log,
    );
    publisher_state.shared_region_runtime = Some(runtime.clone());

    publisher_state.acquire_object_write(&mut publisher_objects, object)?;
    publisher_state.stage_struct_field(&mut publisher_objects, object, 0, ObjectValue::I32(11))?;
    commit_active_file_backed_publications_for_test(
        0x718,
        &mut publisher_objects,
        &mut publisher_state,
    )?;
    assert!(runtime.persistent_object_directory_entry(object)?.is_some());

    let mut owner_objects = ObjectTable::default();
    owner_objects.set_shared_region_runtime(Some(runtime.clone()));
    assert!(owner_objects.refresh_persistent_object_from_shared_directory(object)?);

    let mut requester_objects = ObjectTable::default();
    requester_objects.set_shared_region_runtime(Some(runtime.clone()));
    assert!(requester_objects.refresh_persistent_object_from_shared_directory(object)?);

    let older = TransactionId::from_raw(1);
    let younger = TransactionId::from_raw(2);

    let mut owner_state = TransactionState::default();
    owner_state.shared_region_runtime = Some(runtime.clone());
    owner_state.enter_transaction(younger)?;
    owner_state.acquire_object_write(&mut owner_objects, object)?;
    owner_state.restore_transaction(None)?;
    assert!(owner_state.transaction_is_open(younger));

    let mut requester_state = TransactionState::default();
    requester_state.shared_region_runtime = Some(runtime.clone());
    requester_state.enter_transaction(older)?;
    assert!(requester_state.transaction_is_open(older));

    #[cfg(feature = "transaction-cc-wait-die")]
    {
        let error = requester_state
            .acquire_object_write(&mut requester_objects, object)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("transaction conflict would wait"),
            "{error:?}"
        );
        assert!(!requester_state.owns_object_write(object));
        requester_state.abort()?;
        assert_eq!(current_thread_transaction_for_test(), None);

        owner_state.restore_transaction(Some(younger))?;
        assert!(owner_state.owns_object_write(object));
        owner_state.abort()?;
        assert_eq!(current_thread_transaction_for_test(), None);
        Ok(())
    }

    #[cfg(all(
        not(feature = "transaction-cc-wait-die"),
        feature = "transaction-cc-wound-wait"
    ))]
    {
        requester_state.acquire_object_write(&mut requester_objects, object)?;
        assert!(requester_state.owns_object_write(object));
        requester_state.restore_transaction(None)?;
        assert!(requester_state.transaction_is_open(older));
        assert_eq!(current_thread_transaction_for_test(), None);

        owner_state.restore_transaction(Some(younger))?;
        let error = owner_state.begin_terminal_commit().unwrap_err();
        assert!(
            error
                .to_string()
                .contains("transaction was conflict-aborted by another transaction"),
            "{error:?}"
        );
        assert!(!owner_state.transaction_is_open(younger));
        assert_eq!(current_thread_transaction_for_test(), None);

        requester_state.restore_transaction(Some(older))?;
        assert!(requester_state.owns_object_write(object));
        requester_state.abort()?;
        assert_eq!(current_thread_transaction_for_test(), None);
        Ok(())
    }
}

/// Wait-die and wound-wait block on a conflicting holder and keep a
/// transaction's timestamp across conflict restarts.
mod textbook_waiting_tests {
    use super::*;
    use core::sync::atomic::Ordering;
    use std::sync::{Arc, Barrier, mpsc};
    use std::time::{Duration, Instant};

    const HOLD: Duration = Duration::from_millis(300);

    fn granule(index: u64) -> GranuleId {
        GranuleId::TMemory {
            instance: Some(1),
            memory_index: 0,
            granule_index: index,
        }
    }

    /// Under wait-die the older requester waits for a younger holder; under
    /// wound-wait the younger requester waits for an older holder. Either way
    /// it blocks until the holder releases and then gets the lock; nobody is
    /// aborted.
    #[test]
    fn waiting_requester_blocks_until_the_holder_releases() {
        let wait_die = matches!(
            <crate::runtime::transaction::concurrency::SelectedConcurrencyControl as crate::runtime::transaction::concurrency::ConcurrencyControl>::KIND,
            crate::runtime::transaction::TransactionConcurrencyPolicy::WaitDie
        );
        let runtime = TransactionRegionRuntime::default();
        let held = Arc::new(Barrier::new(2));
        let (older_begun_tx, older_begun_rx) = mpsc::channel();

        let worker = |runtime: TransactionRegionRuntime,
                      held: Arc<Barrier>,
                      waiter: bool,
                      before_begin: Box<dyn FnOnce() + Send>,
                      after_begin: Box<dyn FnOnce() + Send>| {
            std::thread::spawn(move || -> Result<(TransactionId, Duration)> {
                let _cleanup = clear_current_thread_transaction_on_drop_for_test();
                let mut state = TransactionState::default();
                before_begin();
                let transaction = state.begin_with_region_runtime(&runtime)?;
                after_begin();
                let waited = if waiter {
                    held.wait();
                    let start = Instant::now();
                    state.acquire_granule_write(granule(1), 0)?;
                    assert!(state.owns_granule_write(granule(1)));
                    start.elapsed()
                } else {
                    state.acquire_granule_write(granule(1), 0)?;
                    held.wait();
                    std::thread::sleep(HOLD);
                    Duration::ZERO
                };
                state.abort()?;
                Ok((transaction, waited))
            })
        };

        // The older transaction begins first.
        let older = worker(
            runtime.clone(),
            held.clone(),
            wait_die,
            Box::new(|| {}),
            Box::new(move || older_begun_tx.send(()).unwrap()),
        );
        let younger = worker(
            runtime.clone(),
            held,
            !wait_die,
            Box::new(move || older_begun_rx.recv().unwrap()),
            Box::new(|| {}),
        );
        let (older_id, older_waited) = older.join().unwrap().unwrap();
        let (younger_id, younger_waited) = younger.join().unwrap().unwrap();
        assert!(older_id < younger_id);
        let waited = if wait_die { older_waited } else { younger_waited };
        assert!(
            waited >= HOLD - Duration::from_millis(50),
            "the waiter must block while the holder holds the lock: {waited:?}"
        );
        assert_eq!(runtime.registered_timestamps_for_test(), 0);
    }

    /// Wound-wait: an older transaction wounds a younger one that is itself
    /// waiting (for the older one's lock); the victim wakes and aborts.
    #[test]
    #[cfg(feature = "transaction-cc-wound-wait")]
    fn wound_wait_wounded_waiter_wakes_and_aborts() {
        let runtime = TransactionRegionRuntime::default();
        let older_holds = Arc::new(Barrier::new(2));
        let younger_holds = Arc::new(Barrier::new(2));
        let (older_begun_tx, older_begun_rx) = mpsc::channel();

        let older = {
            let runtime = runtime.clone();
            let older_holds = older_holds.clone();
            let younger_holds = younger_holds.clone();
            std::thread::spawn(move || -> Result<()> {
                let _cleanup = clear_current_thread_transaction_on_drop_for_test();
                let mut state = TransactionState::default();
                state.begin_with_region_runtime(&runtime)?;
                older_begun_tx.send(()).unwrap();
                state.acquire_granule_write(granule(1), 0)?;
                older_holds.wait();
                younger_holds.wait();
                // Let the younger transaction block on granule 1.
                std::thread::sleep(Duration::from_millis(200));
                state.acquire_granule_write(granule(2), 0)?;
                assert!(state.owns_granule_write(granule(2)));
                state.abort()
            })
        };
        let younger = std::thread::spawn(move || -> Result<Duration> {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let mut state = TransactionState::default();
            older_begun_rx.recv().unwrap();
            state.begin_with_region_runtime(&runtime)?;
            older_holds.wait();
            state.acquire_granule_write(granule(2), 0)?;
            younger_holds.wait();
            let start = Instant::now();
            let error = state.acquire_granule_write(granule(1), 0).unwrap_err();
            assert!(
                format!("{error:#}").contains("conflict-aborted"),
                "{error:#}"
            );
            let woke = start.elapsed();
            state.abort()?;
            Ok(woke)
        });
        older.join().unwrap().unwrap();
        let woke = younger.join().unwrap().unwrap();
        assert!(woke < Duration::from_secs(10), "{woke:?}");
    }

    /// A requester whose thread runs another live transaction (here a
    /// suspended workspace) must not block: blocking would stall that
    /// transaction, which nobody else can run, and the TLA+ model shows the
    /// resulting deadlock. It aborts as a conflict instead.
    #[test]
    fn waiter_sharing_its_thread_aborts_instead_of_blocking() {
        let wait_die = matches!(
            <crate::runtime::transaction::concurrency::SelectedConcurrencyControl as crate::runtime::transaction::concurrency::ConcurrencyControl>::KIND,
            crate::runtime::transaction::TransactionConcurrencyPolicy::WaitDie
        );
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let runtime = TransactionRegionRuntime::default();
        let suspended_id = TransactionId::from_raw(1_000_000);
        let mut suspended = TransactionState::default();
        suspended.shared_region_runtime = Some(runtime.clone());
        suspended.enter_transaction(suspended_id).unwrap();
        suspended.restore_transaction(None).unwrap();

        let mut state = TransactionState::default();
        // Wait-die waits when older, wound-wait when younger than the holder.
        if wait_die {
            state.begin_with_region_runtime(&runtime).unwrap();
        }
        let holds = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let holder = {
            let runtime = runtime.clone();
            let holds = holds.clone();
            let release = release.clone();
            std::thread::spawn(move || -> Result<()> {
                let _cleanup = clear_current_thread_transaction_on_drop_for_test();
                let mut holder = TransactionState::default();
                holder.begin_with_region_runtime(&runtime)?;
                holder.acquire_granule_write(granule(3), 0)?;
                holds.wait();
                release.wait();
                holder.abort()
            })
        };
        holds.wait();
        if !wait_die {
            state.begin_with_region_runtime(&runtime).unwrap();
        }
        let start = Instant::now();
        let error = state.acquire_granule_write(granule(3), 0).unwrap_err();
        assert!(
            format!("{error:#}").contains("which runs other transactions"),
            "{error:#}"
        );
        assert!(start.elapsed() < Duration::from_secs(5));
        state.abort().unwrap();
        release.wait();
        holder.join().unwrap().unwrap();
        suspended.enter_transaction(suspended_id).unwrap();
        suspended.abort().unwrap();
    }

    /// A conflict restart keeps the original timestamp; any other abort, or
    /// a commit, does not carry it further.
    #[test]
    fn conflict_restart_keeps_the_original_timestamp() {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let runtime = TransactionRegionRuntime::default();
        let mut state = TransactionState::default();
        let first = state.begin_with_region_runtime(&runtime).unwrap();
        assert_eq!(runtime.transaction_timestamp(first), first);
        state.note_conflict_restart();
        state.abort().unwrap();

        let second = state.begin_with_region_runtime(&runtime).unwrap();
        assert_ne!(second, first);
        assert_eq!(runtime.transaction_timestamp(second), first);
        state.note_conflict_restart();
        state.abort().unwrap();

        let third = state.begin_with_region_runtime(&runtime).unwrap();
        assert_eq!(runtime.transaction_timestamp(third), first, "restarts keep aging");
        state.abort().unwrap();

        let fourth = state.begin_with_region_runtime(&runtime).unwrap();
        assert_eq!(runtime.transaction_timestamp(fourth), fourth);
        state.abort().unwrap();
        assert_eq!(runtime.registered_timestamps_for_test(), 0);
    }

    enum HolderCommand {
        Acquire,
        Release,
    }

    /// A guest transaction that loses a conflict inside `tref.cast_read` or
    /// `tref.cast_write` exits through the structured conflict path in
    /// `vm/libcalls.rs`, not through `abort_active_transaction_on_error`. That
    /// path must also keep the transaction's original timestamp for the
    /// restart.
    ///
    /// The conflicting owner is a second transaction on the same region
    /// runtime, on its own thread. Wait-die: the owner is older and holds the
    /// record, so the younger guest dies at the cast. Wound-wait: the guest
    /// first reads the record, an older transaction then wounds it by writing
    /// the record, and the guest's cast observes the wound. Under MVCC the
    /// read cast takes no lock, so only the write cast restarts; under
    /// wound-wait the guest then holds nothing for the older owner to wound,
    /// so its write cast waits for the owner (the younger waits) and leaves
    /// through the same conflict path when the lock wait times out (~30 s).
    #[test]
    fn guest_tref_cast_conflict_restart_keeps_the_original_timestamp() {
        let wait_die = matches!(
            <crate::runtime::transaction::concurrency::SelectedConcurrencyControl as crate::runtime::transaction::concurrency::ConcurrencyControl>::KIND,
            crate::runtime::transaction::TransactionConcurrencyPolicy::WaitDie
        );
        for op in ["read", "write"] {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let mut config = crate::Config::new();
            config.wasm_gc(true);
            let engine = crate::Engine::new(&config).unwrap();
            let (prelude, cast) = if op == "read" {
                (
                    "(drop (tstruct.get $s 0 (tref.cast_read (tglobal.get $g))))",
                    "(drop (tstruct.get $s 0 (tref.cast_read (tglobal.get $g))))",
                )
            } else {
                (
                    "(drop (tstruct.get $s 0 (tref.cast_read (tglobal.get $g))))",
                    "(tstruct.set $s 0 (tref.cast_write (tglobal.get $g)) (i32.const 1))",
                )
            };
            // Wait-die needs no prelude: the owner already holds the record.
            let prelude = if wait_die { "" } else { prelude };
            let module = transaction_test_module(
                &engine,
                &format!(
                    r#"
                    (module
                      (type $s (tstruct (field (mut i32))))
                      (import "host" "observe" (func $observe))
                      (import "host" "wound" (func $wound))
                      (pglobal $g (mut (tref null $s)) (tref.null $s))
                      (tfunc (export "init")
                        (tglobal.set $g (tstruct.new $s (i32.const 7))))
                      (func (export "attempt") (result i32)
                        (tblock (result i32)
                          ((call $observe)
                           {prelude}
                           (call $wound)
                           {cast}
                           (i32.const 0))
                          (else (drop) (i32.const -1)))))
                "#
                ),
            );
            let runtime = TransactionRegionRuntime::new_for_test();
            let observed =
                Arc::new(std::sync::Mutex::new(Vec::<(TransactionId, TransactionId)>::new()));
            let (command_tx, command_rx) = mpsc::channel::<HolderCommand>();
            let (ack_tx, ack_rx) = mpsc::channel::<()>();
            let command_tx = Arc::new(std::sync::Mutex::new(command_tx));
            let ack_rx = Arc::new(std::sync::Mutex::new(ack_rx));
            let wound_armed = Arc::new(core::sync::atomic::AtomicBool::new(!wait_die));

            let mut store = crate::Store::new(&engine, ());
            store.set_transaction_region_runtime_for_test(runtime.clone());
            let mut linker = crate::Linker::new(&engine);
            {
                let runtime = runtime.clone();
                let observed = observed.clone();
                linker
                    .func_wrap(
                        "host",
                        "observe",
                        move |caller: crate::Caller<'_, ()>| -> Result<()> {
                            let id = caller
                                .store
                                .0
                                .transaction_state()
                                .active_transaction()
                                .context("guest attempt runs in a transaction")?;
                            observed
                                .lock()
                                .unwrap()
                                .push((id, runtime.transaction_timestamp(id)));
                            Ok(())
                        },
                    )
                    .unwrap();
            }
            {
                let command_tx = command_tx.clone();
                let ack_rx = ack_rx.clone();
                let wound_armed = wound_armed.clone();
                linker
                    .func_wrap("host", "wound", move || -> Result<()> {
                        if wound_armed.swap(false, Ordering::SeqCst) {
                            command_tx.lock().unwrap().send(HolderCommand::Acquire)?;
                            ack_rx.lock().unwrap().recv()?;
                        }
                        Ok(())
                    })
                    .unwrap();
            }
            let instance = linker.instantiate(&mut store, &module).unwrap();
            instance
                .get_typed_func::<(), ()>(&mut store, "init")
                .unwrap()
                .call(&mut store, ())
                .unwrap();
            let attempt = instance
                .get_typed_func::<(), i32>(&mut store, "attempt")
                .unwrap();
            let object_table = store.transaction_object_table_mut();
            let objects = object_table.persistent_object_ids().unwrap();
            assert_eq!(objects.len(), 1, "{op}");
            let record = object_table
                .granule_id(objects.into_iter().next().unwrap())
                .unwrap();

            // The owner begins before the guest, so it is the older one.
            let (begun_tx, begun_rx) = mpsc::channel();
            let owner = {
                let runtime = runtime.clone();
                std::thread::spawn(move || -> Result<()> {
                    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
                    let mut state = TransactionState::default();
                    state.begin_with_region_runtime(&runtime)?;
                    begun_tx.send(()).unwrap();
                    loop {
                        match command_rx.recv()? {
                            HolderCommand::Acquire => {
                                state.acquire_granule_write(record, 0)?;
                                ack_tx.send(()).unwrap();
                            }
                            HolderCommand::Release => return state.abort(),
                        }
                    }
                })
            };
            begun_rx.recv().unwrap();
            if wait_die {
                command_tx.lock().unwrap().send(HolderCommand::Acquire).unwrap();
                ack_rx.lock().unwrap().recv().unwrap();
            }

            if op == "read"
                && <crate::runtime::transaction::visibility::SelectedVisibility as crate::runtime::transaction::visibility::Visibility>::MULTIVERSION
            {
                // MVCC: `tref.cast_read` reads the transaction's snapshot and
                // takes no lock, so there is no conflict to restart from; the
                // read commits without waiting while the owner holds the
                // record. The restart property is exercised by the write cast.
                assert_eq!(attempt.call(&mut store, ()).unwrap(), 0, "{op}: snapshot read");
                command_tx.lock().unwrap().send(HolderCommand::Release).unwrap();
                owner.join().unwrap().unwrap();
                assert_eq!(runtime.registered_timestamps_for_test(), 0, "{op}");
                continue;
            }
            assert_eq!(attempt.call(&mut store, ()).unwrap(), -1, "{op}: conflict exit");
            let first = *observed.lock().unwrap().last().unwrap();
            assert_eq!(first.1, first.0, "{op}: a fresh transaction is its own timestamp");

            command_tx.lock().unwrap().send(HolderCommand::Release).unwrap();
            owner.join().unwrap().unwrap();
            assert_eq!(attempt.call(&mut store, ()).unwrap(), 0, "{op}: retry commits");
            let second = *observed.lock().unwrap().last().unwrap();
            assert_ne!(second.0, first.0, "{op}: the retry is a new transaction");
            assert_eq!(
                second.1, first.0,
                "{op}: the restart after a tref.cast_{op} conflict must keep the original timestamp"
            );

            // The kept timestamp is spent by the retry's begin; the next fresh
            // transaction is its own timestamp again.
            assert_eq!(attempt.call(&mut store, ()).unwrap(), 0, "{op}");
            let third = *observed.lock().unwrap().last().unwrap();
            assert_eq!(third.1, third.0, "{op}");
            assert_eq!(runtime.registered_timestamps_for_test(), 0, "{op}");
        }
    }

    /// Wait-die liveness under shared read locks (2026-11-23): the oldest
    /// transaction holds a read lock and waits to upgrade it while younger
    /// transactions spin read, write (die), restart with their timestamp,
    /// read again, with no back-off. Each holds its read lock for
    /// `READ_TO_WRITE` before it writes, which stands for the file-backed
    /// access between the benchmark's read and write. The oldest must get the write lock in
    /// bounded time. Before waiting requests were queued, the younger readers
    /// kept the read set non-empty at every retry of the woken writer, and the
    /// writer never got the lock (the cc-bench file-backed hot-key cell).
    /// Bounded: if the writer is not granted within `LIMIT`, the spinners are
    /// stopped, which lets it finish, and the test fails.
    #[test]
    #[cfg(all(feature = "transaction-cc-wait-die", not(feature = "transaction-mvcc")))]
    fn wait_die_oldest_upgrader_is_not_starved_by_restarting_readers() {
        use core::sync::atomic::AtomicBool;
        const SPINNERS: usize = 8;
        const LIMIT: Duration = Duration::from_secs(10);
        const READ_TO_WRITE: Duration = Duration::from_micros(200);
        let runtime = TransactionRegionRuntime::default();
        let hot = granule(21);
        let stop = Arc::new(AtomicBool::new(false));
        let reading = Arc::new(Barrier::new(SPINNERS + 1));
        let (older_begun_tx, older_begun_rx) = mpsc::channel();
        let (granted_tx, granted_rx) = mpsc::channel();

        let older = {
            let runtime = runtime.clone();
            let reading = reading.clone();
            std::thread::spawn(move || -> Result<()> {
                let _cleanup = clear_current_thread_transaction_on_drop_for_test();
                let mut state = TransactionState::default();
                state.begin_with_region_runtime(&runtime)?;
                state.acquire_granule_read(hot, 0)?;
                older_begun_tx.send(()).unwrap();
                // Every spinner has a younger read lock on `hot` now.
                reading.wait();
                let start = Instant::now();
                state.acquire_granule_write(hot, 0)?;
                assert!(state.owns_granule_write(hot));
                granted_tx.send(start.elapsed()).unwrap();
                state.abort()
            })
        };
        older_begun_rx.recv().unwrap();
        let spinners = (0..SPINNERS)
            .map(|_| {
                let runtime = runtime.clone();
                let reading = reading.clone();
                let stop = stop.clone();
                std::thread::spawn(move || -> Result<u64> {
                    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
                    let mut state = TransactionState::default();
                    state.begin_with_region_runtime(&runtime)?;
                    state.acquire_granule_read(hot, 0)?;
                    reading.wait();
                    let mut deaths = 0u64;
                    while !stop.load(Ordering::Acquire) {
                        let result = state.acquire_granule_read(hot, 0).and_then(|_| {
                            std::thread::sleep(READ_TO_WRITE);
                            state.acquire_granule_write(hot, 0)
                        });
                        match result {
                            Err(error)
                                if crate::runtime::transaction::transaction_error_is_conflict(
                                    &error,
                                ) =>
                            {
                                deaths += 1;
                                state.note_conflict_restart();
                                state.abort()?;
                                state.begin_with_region_runtime(&runtime)?;
                            }
                            Err(error) => return Err(error),
                            // Granted after the older one finished: start over.
                            Ok(_) => {
                                state.abort()?;
                                state.begin_with_region_runtime(&runtime)?;
                            }
                        }
                    }
                    state.abort()?;
                    Ok(deaths)
                })
            })
            .collect::<Vec<_>>();

        let granted = granted_rx.recv_timeout(LIMIT);
        stop.store(true, Ordering::Release);
        let deaths: u64 = spinners
            .into_iter()
            .map(|spinner| spinner.join().unwrap().unwrap())
            .sum();
        older.join().unwrap().unwrap();
        let waited = granted.unwrap_or_else(|_| {
            panic!("the oldest writer was starved for {LIMIT:?} ({deaths} younger deaths)")
        });
        eprintln!("oldest writer granted after {waited:?} ({deaths} younger deaths)");
        assert!(waited < LIMIT, "{waited:?}");
        assert_eq!(runtime.registered_timestamps_for_test(), 0);
    }
}
