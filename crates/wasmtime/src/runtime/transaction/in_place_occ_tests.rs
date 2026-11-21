//! In-place homes (Undo, Redo) under the policies whose reads do not exclude
//! a committer: optimistic validation and timestamp ordering (item C of
//! `docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`; model
//! `tests/transaction_gc_tla/inplace_occ`).
//!
//! Single-version: every read of a mapped home is the home version store's
//! validated read (`VALIDATED_HOME_READS`): the newest committed version,
//! never a pending or torn one, and conflicts are still decided by the
//! policy's validation at commit. MVCC: snapshot reads are the store's, and
//! the certification permit orders a home's committers (R10).
//!
//! Readers in other Stores attach to the writer's region
//! (`adopt_shared_runtime_for_test`) and run their own instance of the module.

use super::home_versions::{HomeIo, HomeLoc};
use super::in_place_home_tests::{call, get, module, open};
use super::logging::{LoggingScheme, SelectedLoggingScheme};
use super::object_heap::decode_record_bytes;
use super::region_runtime::TransactionRegionRuntime;
use super::version_store::VALIDATED_HOME_READS;
use super::visibility::{SelectedVisibility, Visibility};
use super::{ObjectId, ObjectPayload, ObjectValue, TransactionId};
use super::clear_current_thread_transaction_on_drop_for_test;
use crate::prelude::*;
use crate::{AsContextMut, Engine, Instance, Module, Store};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const MVCC: bool = <SelectedVisibility as Visibility>::MULTIVERSION;
/// Redo installs after the commit point: a paused commit has written no home.
const REDO: bool = <SelectedLoggingScheme as LoggingScheme>::HOMES_AFTER_COMMIT;
/// Header (32 bytes, padded) plus two 20-byte value slots of the test object.
const RECORD_LEN: u32 = 32 + 2 * 20;
/// A failure before the commit point of a commit whose outcome needs
/// recovery closes the whole region, not only the failing Store and new
/// publications: on offsets `BoundPublication::mark_recovery_required`
/// quarantines user admission and the certification authorities of every
/// Store (`quarantine_direct_chain_publications`). Under Undo a failure after
/// a home write is such a commit (M02 2.3.5); Redo writes no home first.
const REGION_QUARANTINE: bool = super::addressing::SELECTED_IS_OFFSET && !REDO;
/// Conflicts one writer round may take before the test reports the writer
/// as starved instead of retrying forever. The object-table builds need a
/// few dozen per round (at most about 3,500 over a whole run).
const STARVED_AFTER: usize = 100_000;
/// Pause between two reads of one reader thread. Under a policy whose reads
/// refuse an older writer (`READS_REFUSE_OLDER_WRITERS`, timestamp
/// ordering) every read raises the object's read timestamp, and a writer
/// that began before it is refused; the policy has no aging, so readers that
/// read more often than a writer's begin-to-write window can starve it for
/// ever (a known liveness limit, M03). On offsets that window (resolving the
/// word, refreshing the object from the shared directory) is longer than a
/// reader's cycle. Spacing the reads leaves the writers windows that fit;
/// the reads themselves, and so the safety property, are unchanged, and
/// [`STARVED_AFTER`] still bounds every writer round.
const READER_SPACING: std::time::Duration =
    if <super::concurrency::SelectedConcurrencyControl as super::concurrency::ConcurrencyControl>::READS_REFUSE_OLDER_WRITERS {
        std::time::Duration::from_millis(1)
    } else {
        std::time::Duration::ZERO
    };

fn runtime(store: &Store<()>) -> TransactionRegionRuntime {
    store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .expect("a persistent Store has a shared runtime")
        .clone()
}

fn root_id(store: &Store<()>) -> Result<ObjectId> {
    Ok(*store
        .transaction_state()
        .persistent_root_ids()?
        .iter()
        .next()
        .context("no persistent root")?)
}

fn pair_of(payload: &ObjectPayload) -> Result<(i32, i32)> {
    let ObjectPayload::Struct(values) = payload else {
        bail!("the test object is a struct");
    };
    match values.as_slice() {
        [ObjectValue::I32(a), ObjectValue::I32(b)] => Ok((*a, *b)),
        other => bail!("unexpected test object fields {other:?}"),
    }
}

/// A reader of the durable home bytes of `store`'s root, read directly (not
/// through the version store); usable after `store` moved to another thread.
fn home_view(store: &Store<()>) -> Result<impl Fn() -> Result<(i32, i32)> + use<>> {
    store.transaction_state().attach_home_store_source();
    let id = root_id(store)?;
    let home = HomeLoc {
        data_record_offset: store
            .transaction_object_table()
            .mapped_record_offset_for_test(id)?
            .context("the root has no mapped home")?,
        record_len: RECORD_LEN,
        ..HomeLoc::default()
    };
    let io = runtime(store).home_io().context("home io")?.clone();
    Ok(move || pair_of(&decode_record_bytes(&io.read_home(&home)?)?))
}

/// Another Store attached to `store`'s region. It runs host-side
/// transactions (`begin_suspended`, `read_in`, `write_in`, `commit`): its own
/// instance only provides the commit entry point (its persistent globals are
/// not bound to the region's roots).
fn attach(engine: &Engine, module: &Module, store: &Store<()>) -> Result<(Store<()>, Instance)> {
    let mut other = Store::new(engine, ());
    other.adopt_shared_runtime_for_test(runtime(store))?;
    other
        .transaction_object_table_mut()
        .install_recovered_type_layouts(store.transaction_object_table().type_layouts())?;
    let instance = Instance::new(&mut other, module, &[])?;
    Ok((other, instance))
}

/// Begin a transaction on `store`'s region and suspend it.
fn begin_suspended(store: &mut Store<()>) -> Result<TransactionId> {
    let runtime = runtime(store);
    let id = store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)?;
    store.transaction_state_mut().restore_transaction(None)?;
    Ok(id)
}

/// Run `f` inside the suspended transaction `id`, then suspend it again.
fn within<R>(
    store: &mut Store<()>,
    id: TransactionId,
    f: impl FnOnce(&mut Store<()>) -> Result<R>,
) -> Result<R> {
    store.transaction_state_mut().restore_transaction(Some(id))?;
    let result = f(store);
    if store.transaction_state().active_transaction().is_some() {
        store.transaction_state_mut().restore_transaction(None)?;
    }
    result
}

/// Read `object` inside the suspended transaction `id` (the read is
/// registered with the policy).
fn read_in(store: &mut Store<()>, id: TransactionId, object: ObjectId) -> Result<(i32, i32)> {
    within(store, id, |store| {
        let (state, table) = store.transaction_state_and_object_table_mut();
        state.acquire_object_read(table, object)?;
        pair_of(&state.read_object_payload(table, object)?)
    })
}

/// Read and overwrite `object` with `(value, value)` inside `id`.
fn write_in(store: &mut Store<()>, id: TransactionId, object: ObjectId, value: i32) -> Result<()> {
    within(store, id, |store| {
        let (state, table) = store.transaction_state_and_object_table_mut();
        state.acquire_object_read(table, object)?;
        let _ = state.read_object_payload(table, object)?;
        state.acquire_object_write(table, object)?;
        state.stage_object_payload(
            table,
            object,
            ObjectPayload::Struct(vec![ObjectValue::I32(value), ObjectValue::I32(value)]),
        )?;
        Ok(())
    })
}

/// Commit the suspended transaction `id` through the Wasm commit path. A
/// failed commit leaves no active transaction behind.
fn commit(store: &mut Store<()>, instance: &Instance, id: TransactionId) -> Result<()> {
    store.transaction_state_mut().restore_transaction(Some(id))?;
    let vm: &mut dyn crate::runtime::vm::VMStore = store.as_context_mut().0;
    let result = crate::runtime::vm::libcalls::transaction_commit_for_test(vm, instance.id());
    if store.transaction_state().active_transaction().is_some() {
        let _ = store.transaction_state_mut().abort();
    }
    result
}

/// A whole host-side read-only transaction: the value it read, if it
/// committed.
fn read_committed(store: &mut Store<()>, instance: &Instance, object: ObjectId) -> Result<(i32, i32)> {
    let id = begin_suspended(store)?;
    let read = read_in(store, id, object);
    match read {
        Ok(pair) => commit(store, instance, id).map(|()| pair),
        Err(error) => {
            store.transaction_state_mut().restore_transaction(Some(id))?;
            let _ = store.transaction_state_mut().abort();
            Err(error)
        }
    }
}

/// A whole host-side read-modify-write transaction.
fn write_committed(
    store: &mut Store<()>,
    instance: &Instance,
    object: ObjectId,
    value: i32,
) -> Result<()> {
    let id = begin_suspended(store)?;
    match write_in(store, id, object, value) {
        Ok(()) => commit(store, instance, id),
        Err(error) => {
            store.transaction_state_mut().restore_transaction(Some(id))?;
            let _ = store.transaction_state_mut().abort();
            Err(error)
        }
    }
}

/// A conflict outcome: the policy's validation at commit, MVCC
/// certification, or (inside a `tfunc`) a conflict during the body, which
/// the guest sees as a transaction failure.
fn is_conflict(error: &str) -> bool {
    error.contains("read conflict")
        || error.contains("write conflict")
        || error.contains("transaction MVCC certification conflict")
        || error.contains("conflict-aborted")
        || error.contains("uncaught transaction failure")
}

/// The build admits in-place homes with this policy, single-version reads are
/// the store's validated reads, and no mapped home is borrowed.
#[test]
fn in_place_homes_are_admitted_and_reads_are_validated() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    assert!(SelectedLoggingScheme::IN_PLACE_OBJECTS);
    assert_eq!(VALIDATED_HOME_READS, !MVCC);
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        for value in 2..=5 {
            call(&mut store, &instance, "set", value)?;
            assert_eq!(get(&mut store, &instance)?, (value, value));
        }
        let id = root_id(&store)?;
        let borrowed = store
            .transaction_object_table()
            .borrow_current_table_record(id)?;
        if VALIDATED_HOME_READS || MVCC {
            assert!(borrowed.is_none(), "a mapped in-place home was borrowed");
        }
    }
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(get(&mut store, &instance)?, (5, 5));
    call(&mut store, &instance, "set", 6)?;
    assert_eq!(get(&mut store, &instance)?, (6, 6));
    Ok(())
}

/// A read followed by a commit of the same object by another transaction:
/// the reader's later write must not commit (stale read, lost update).
#[test]
fn a_stale_read_aborts_at_commit() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    call(&mut store, &instance, "seed", 1)?;
    call(&mut store, &instance, "set", 8)?;
    let object = root_id(&store)?;
    let (mut reader, reader_instance) = attach(&engine, &module, &store)?;

    let id = begin_suspended(&mut reader)?;
    assert_eq!(read_in(&mut reader, id, object)?, (8, 8));
    call(&mut store, &instance, "set", 9)?;
    // The reader now writes what it read plus 12: a lost update unless its
    // read is found stale (at the write under timestamp ordering, at commit
    // under optimistic validation and MVCC certification).
    let result = write_in(&mut reader, id, object, 20)
        .and_then(|()| commit(&mut reader, &reader_instance, id));
    let error = format!("{:#}", result.unwrap_err());
    assert!(is_conflict(&error), "a stale read committed: {error}");
    if reader.transaction_state().active_transaction().is_some()
        || reader.transaction_state_mut().restore_transaction(Some(id)).is_ok()
    {
        let _ = reader.transaction_state_mut().abort();
    }
    assert_eq!(get(&mut store, &instance)?, (9, 9));
    assert_eq!(read_committed(&mut reader, &reader_instance, object)?, (9, 9));
    Ok(())
}

/// One commit that fails before its commit point, in a Store of its own
/// (under Undo, after its home write: that Store is quarantined and the
/// region takes no new publication until recovery). Conflicts retry.
fn fail_once(
    engine: &Engine,
    module: &Module,
    store: &Store<()>,
    object: ObjectId,
    value: i32,
    failed: &Mutex<BTreeSet<i32>>,
    conflicts: &mut usize,
) -> Result<()> {
    let (mut failing, failing_instance) = attach(engine, module, store)?;
    loop {
        failing
            .transaction_state_mut()
            .fail_next_commit_before_lp_for_test();
        match write_committed(&mut failing, &failing_instance, object, value) {
            Ok(()) => bail!("the injected failure did not fire"),
            Err(error) => {
                let message = format!("{error:#}");
                if message.contains("transaction test failure before commit LP") {
                    failed.lock().unwrap().insert(value);
                    return Ok(());
                }
                // A conflict ends the attempt before the commit point, with
                // the flag still set.
                let _ = failing
                    .transaction_state_mut()
                    .take_fail_next_commit_before_lp_for_test();
                ensure!(is_conflict(&message), "{message}");
                *conflicts += 1;
            }
        }
    }
}

/// Writers in two Stores against readers in three more, with commits that
/// fail before their commit point (after their homes were written, under
/// Undo): every committed read is untorn (both fields equal) and is a
/// committed value, never the value of a failed commit.
///
/// Under Undo such a failure quarantines its Store and the region takes no
/// new publication until recovery, so it is the last write: the readers go
/// on reading after it (on offsets the region admits no transaction until
/// recovery, [`REGION_QUARANTINE`]: the readers stop with that error, and a
/// reopen reads a committed value). Under Redo every fifth commit of writer A
/// fails. Under timestamp ordering the readers pause between reads
/// ([`READER_SPACING`]); the writers' starvation is a liveness limit of the
/// policy, not what this test checks.
#[test]
fn concurrent_readers_never_commit_a_torn_or_uncommitted_home() -> Result<()> {
    // MVCC commits retain more region blocks between collections (the test
    // runs none), so the MVCC rows write less.
    const WRITES: i32 = if MVCC { 60 } else { 150 };
    const READERS: usize = 3;
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    call(&mut store, &instance, "seed", 0)?;
    let committed = Arc::new(Mutex::new(BTreeSet::from([0])));
    let failed = Arc::new(Mutex::new(BTreeSet::new()));
    let done = Arc::new(AtomicBool::new(false));
    let after_failure = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let failure_phase = Arc::new(AtomicBool::new(false));

    let object = root_id(&store)?;
    let mut readers = Vec::new();
    for _ in 0..READERS {
        let (mut other, other_instance) = attach(&engine, &module, &store)?;
        let (done, after_failure, failure_phase) =
            (done.clone(), after_failure.clone(), failure_phase.clone());
        readers.push(std::thread::spawn(move || -> Result<(Vec<i32>, usize, Option<String>)> {
            let _clear = clear_current_thread_transaction_on_drop_for_test();
            let mut seen = Vec::new();
            let mut conflicts = 0;
            while !done.load(Ordering::Acquire) || seen.len() < 20 {
                let late = failure_phase.load(Ordering::Acquire);
                match read_committed(&mut other, &other_instance, object) {
                    Ok((a, b)) => {
                        ensure!(a == b, "a committed read was torn: ({a}, {b})");
                        seen.push(a);
                        if late {
                            after_failure.fetch_add(1, Ordering::AcqRel);
                        }
                    }
                    Err(error) if is_conflict(&format!("{error:#}")) => conflicts += 1,
                    Err(error) if REGION_QUARANTINE && late => {
                        return Ok((seen, conflicts, Some(format!("{error:#}"))));
                    }
                    Err(error) => return Err(error),
                }
                if !READER_SPACING.is_zero() {
                    std::thread::sleep(READER_SPACING);
                }
            }
            Ok((seen, conflicts, None))
        }));
    }
    // Writer A: the main Store, odd values; every fifth commit fails after
    // its homes were written (Undo) or registered (Redo).
    // Writer B: another Store, even values.
    let (mut second, second_instance) = attach(&engine, &module, &store)?;
    let writer_b = {
        let committed = committed.clone();
        std::thread::spawn(move || -> Result<usize> {
            let _clear = clear_current_thread_transaction_on_drop_for_test();
            let mut conflicts = 0;
            for round in 1..=WRITES {
                let value = 2 * round;
                let mut tries = 0;
                loop {
                    match write_committed(&mut second, &second_instance, object, value) {
                        Ok(()) => {
                            committed.lock().unwrap().insert(value);
                            break;
                        }
                        Err(error) if is_conflict(&format!("{error:#}")) => conflicts += 1,
                        Err(error) => return Err(error),
                    }
                    tries += 1;
                    ensure!(tries < STARVED_AFTER, "writer B starved in round {round}");
                }
            }
            Ok(conflicts)
        })
    };
    let mut conflicts_a = 0;
    for round in 1..=WRITES {
        let value = 2 * round - 1;
        if REDO && round % 5 == 0 {
            fail_once(&engine, &module, &store, object, value, &failed, &mut conflicts_a)?;
            continue;
        }
        let mut tries = 0;
        loop {
            match call(&mut store, &instance, "set", value) {
                Ok(()) => {
                    committed.lock().unwrap().insert(value);
                    break;
                }
                Err(error) if is_conflict(&format!("{error:#}")) => conflicts_a += 1,
                Err(error) => return Err(error),
            }
            tries += 1;
            if tries >= STARVED_AFTER {
                // Stop the readers so the test ends with this error.
                done.store(true, Ordering::Release);
                bail!("writer A starved in round {round} ({tries} conflicts)");
            }
        }
    }
    let conflicts_b = writer_b.join().unwrap()?;
    // The last write fails (under Undo, after writing the home); the readers
    // keep reading after it.
    failure_phase.store(true, Ordering::Release);
    fail_once(&engine, &module, &store, object, 2 * WRITES + 1, &failed, &mut conflicts_a)?;
    let start = after_failure.load(Ordering::Acquire);
    // A reader that ended (with an error) reads no more: stop waiting and
    // report its error below instead of spinning.
    while after_failure.load(Ordering::Acquire) < start + READERS * 10
        && !readers.iter().any(|reader| reader.is_finished())
    {
        std::thread::yield_now();
    }
    done.store(true, Ordering::Release);
    let committed = committed.lock().unwrap().clone();
    let failed = failed.lock().unwrap().clone();
    assert!(!failed.is_empty(), "no injected failure fired");
    let mut reads = 0;
    let mut reader_conflicts = 0;
    for reader in readers {
        let (seen, conflicts, stopped) = reader.join().unwrap()?;
        if let Some(error) = stopped {
            // The quarantine closes user admission: a reader sees it as
            // recovery, or as closed admission at whichever check it
            // reaches first (a new region permit, or the mutation check of
            // a read already admitted; `region_runtime.rs`).
            ensure!(
                error.contains("recovery required")
                    || error.contains("must be resumed before mutation")
                    || error.contains("must finish before mutation"),
                "a reader stopped after the failure for another reason: {error}"
            );
        }
        reader_conflicts += conflicts;
        for value in seen {
            ensure!(
                !failed.contains(&value),
                "a reader committed {value}, the value of a failed commit"
            );
            ensure!(
                committed.contains(&value),
                "a reader committed {value}, which no writer committed"
            );
            reads += 1;
        }
    }
    let retries = runtime(&store)
        .home_store_counters()
        .map(|c| c.generation_retries)
        .unwrap_or(0);
    let (a, b) = if REGION_QUARANTINE {
        drop((store, instance));
        let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
        get(&mut store, &instance)?
    } else {
        get(&mut store, &instance)?
    };
    assert_eq!(a, b);
    assert!(committed.contains(&a));
    eprintln!(
        "in-place {:?} readers: {reads} committed reads, {reader_conflicts} reader conflicts, \
         writer conflicts {conflicts_a}/{conflicts_b}, {} failed commits, {retries} validated-read retries",
        <super::concurrency::SelectedConcurrencyControl as super::concurrency::ConcurrencyControl>::KIND,
        failed.len(),
    );
    assert!(reads >= READERS * 20);
    Ok(())
}

#[cfg(not(feature = "transaction-mvcc"))]
mod single_version {
    use super::*;

    // The paused-writer tests are single-version (the gate is in that commit).
    use super::super::region_runtime::{TRANSACTION_TEST_GATE_TIMEOUT, TransactionTestGate};

    /// A writer paused between its home write (Undo) or registration (Redo) and
    /// its commit point: a reader in another Store reads the committed version
    /// from the store, not the home; once the writer commits, that reader's
    /// commit fails validation, and a new read sees the new version. With the
    /// writer failing instead, the reader commits what it read, which is the
    /// committed version.
    fn paused_writer_case(writer_fails: bool) -> Result<()> {
        let _clear = clear_current_thread_transaction_on_drop_for_test();
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        call(&mut store, &instance, "set", 8)?;
        let object = root_id(&store)?;
        let home_pair = home_view(&store)?;
        let (mut reader, reader_instance) = attach(&engine, &module, &store)?;

        let gate = Arc::new(TransactionTestGate::new(1));
        store
            .transaction_state_mut()
            .pause_next_commit_before_lp_for_test(gate.clone());
        if writer_fails {
            store
                .transaction_state_mut()
                .fail_next_commit_before_lp_for_test();
        }
        let writer = std::thread::spawn(move || -> Result<(Store<()>, Instance, Result<()>)> {
            let _clear = clear_current_thread_transaction_on_drop_for_test();
            let result = call(&mut store, &instance, "set", 9);
            Ok((store, instance, result))
        });
        assert!(
            gate.wait_until_reached(TRANSACTION_TEST_GATE_TIMEOUT)?,
            "the writer did not reach its commit point"
        );

        // The home: Undo holds the uncommitted (9, 9), Redo the committed (8, 8).
        let raw = home_pair()?;
        assert_eq!(raw, if REDO { (8, 8) } else { (9, 9) });
        // The reader's validated read returns the committed version.
        let id = begin_suspended(&mut reader)?;
        let read = read_in(&mut reader, id, object);
        gate.release()?;
        let (mut store, instance, written) = writer.join().unwrap()?;
        assert_eq!(read?, (8, 8), "a reader saw an uncommitted or torn home");

        let committed = commit(&mut reader, &reader_instance, id);
        if writer_fails {
            let error = format!("{:#}", written.unwrap_err());
            assert!(error.contains("transaction test failure before commit LP"), "{error}");
            // The reader read the committed version, so committing it is
            // correct. Whether it may: a Redo writer's abort bumps the version
            // of what it wrote (a conservative conflict); an Undo writer that
            // already wrote a home quarantines its Store instead (recovery owns
            // the homes), which bumps nothing.
            if let Err(error) = committed {
                let error = format!("{error:#}");
                assert!(
                    (REDO && is_conflict(&error))
                        || (REGION_QUARANTINE && error.contains("must be resumed before mutation")),
                    "{error}"
                );
            }
            assert_eq!(home_pair()?, (8, 8), "the home was not restored");
            if !REGION_QUARANTINE {
                assert_eq!(read_committed(&mut reader, &reader_instance, object)?, (8, 8));
            }
            // Undo: the failure came after a home write, so the writer's Store
            // is quarantined and the region takes no new publication until
            // recovery; a reopen recovers it. Redo: the same reopen.
            drop((reader, reader_instance, store, instance));
            let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
            assert_eq!(get(&mut store, &instance)?, (8, 8));
            call(&mut store, &instance, "set", 10)?;
            assert_eq!(get(&mut store, &instance)?, (10, 10));
            return Ok(());
        } else {
            written?;
            let error = format!("{:#}", committed.unwrap_err());
            assert!(is_conflict(&error), "a stale read committed: {error}");
            assert_eq!(read_committed(&mut reader, &reader_instance, object)?, (9, 9));
            assert_eq!(home_pair()?, (9, 9));
            call(&mut store, &instance, "set", 10)?;
        }
        assert_eq!(read_committed(&mut reader, &reader_instance, object)?, (10, 10));
        assert_eq!(home_pair()?, (10, 10));
        Ok(())
    }

    #[test]
    fn a_reader_takes_the_committed_version_while_a_writer_is_mid_commit() -> Result<()> {
        paused_writer_case(false)
    }

    #[test]
    fn a_reader_of_a_failed_writer_commits_the_committed_version() -> Result<()> {
        paused_writer_case(true)
    }
}
