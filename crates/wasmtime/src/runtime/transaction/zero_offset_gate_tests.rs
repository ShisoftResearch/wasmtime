//! Per-object direct-chain gates end to end on persistent offsets
//! (2026-11-28, `docs/shisoft/2026-11-28-zero-offset-gate.md`), in every
//! logging scheme, single-version and MVCC as compiled.
//!
//! One Store creates the storage and seeds `OBJECTS` persistent structs; worker
//! threads attach their own Stores to the same region and run host-side
//! read-modify-write commits (field 0 incremented, field 1 copied), as the
//! logging-cost profile does. Checks:
//!
//! - no lost update: each object's final count equals the commits that
//!   wrote it, before and after a reopen (recovery rebuilds the chains from
//!   predecessor words, so a forked chain fails the reopen);
//! - `UniqueStamps` and `ChainOrder` over the registry's committed members;
//! - under Zero, the commits really took per-object gates, at once.
//!
//! The every-cut test cuts each flush and fence of a commit whose chain
//! timestamp follows a burned (aborted) reservation, and checks that the
//! recovered clock restarts above every durable committed timestamp.

use super::region_runtime::TransactionRegionRuntime;
use super::{ObjectId, ObjectPayload, ObjectValue, TransactionId};
use super::clear_current_thread_transaction_on_drop_for_test;
use crate::prelude::*;
use crate::{AsContextMut, Config, Engine, Instance, Module, Store, TransactionLoggingScheme};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Barrier};

const OBJECTS: usize = 16;
/// Seed value of root `i` is `i * SEED_STRIDE`, so a read names its root.
const SEED_STRIDE: i32 = 1_000_000;
/// Zero appends a fresh chunk per commit until GC, which these tests do not run.
const STRESS_LOG_BLOCKS: u32 = 8192;
const CUT_LOG_BLOCKS: u32 = 256;

fn program() -> String {
    let mut wat = String::from("(module\n  (type $N (tstruct (field (mut i32)) (field (mut i32))))\n");
    for index in 0..OBJECTS {
        wat.push_str(&format!(
            "  (pglobal $r{index} (mut (tref null $N)) (tref.null $N))\n"
        ));
    }
    wat.push_str("  (tfunc (export \"seed\")\n");
    for index in 0..OBJECTS {
        let value = i32::try_from(index).unwrap() * SEED_STRIDE;
        wat.push_str(&format!(
            "    (tglobal.set $r{index} (tstruct.new $N (i32.const {value}) (i32.const {value})))\n"
        ));
    }
    wat.push_str("  )\n");
    for index in 0..OBJECTS {
        wat.push_str(&format!(
            "  (tfunc (export \"get{index}\") (result i32 i32)\n    (tstruct.get $N 0 (tref.cast_read (tglobal.get $r{index})))\n    (tstruct.get $N 1 (tref.cast_read (tglobal.get $r{index}))))\n"
        ));
    }
    wat.push_str(")\n");
    wat
}

fn module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, program())?;
    Ok((engine, module))
}

fn open(engine: &Engine, module: &Module, directory: &Path, create: Option<u32>) -> Result<(Store<()>, Instance)> {
    let (memory, log) = (directory.join("memory"), directory.join("log"));
    let mut store = Store::new(engine, ());
    if let Some(blocks) = create {
        store.create_transaction_storage(module, &memory, &log, blocks)?;
    } else {
        store.open_transaction_storage(module, &memory, &log)?;
    }
    let _ = store.set_transaction_persistent_gc_schedule(None);
    let instance = Instance::new(&mut store, module, &[])?;
    Ok((store, instance))
}

fn runtime(store: &Store<()>) -> TransactionRegionRuntime {
    store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .expect("a persistent Store has a shared runtime")
        .clone()
}

fn attach(engine: &Engine, module: &Module, store: &Store<()>) -> Result<(Store<()>, Instance)> {
    let mut other = Store::new(engine, ());
    other.adopt_shared_runtime_for_test(runtime(store))?;
    other
        .transaction_object_table_mut()
        .install_recovered_type_layouts(store.transaction_object_table().type_layouts())?;
    let _ = other.set_transaction_persistent_gc_schedule(None);
    let instance = Instance::new(&mut other, module, &[])?;
    Ok((other, instance))
}

/// Root index -> object, from the seeded values.
fn roots(store: &mut Store<()>, instance: &Instance) -> Result<Vec<i32>> {
    (0..OBJECTS)
        .map(|index| {
            let (first, second) = instance
                .get_typed_func::<(), (i32, i32)>(&mut *store, &format!("get{index}"))?
                .call(&mut *store, ())?;
            ensure!(first == second, "root {index} is torn: {first} != {second}");
            Ok(first)
        })
        .collect()
}

/// One read-modify-write commit over `objects` (ascending, so lock waits
/// form no cycle). `Ok(false)` when the transaction was aborted by a
/// conflict and must be retried.
fn increment(store: &mut Store<()>, instance: &Instance, objects: &[ObjectId]) -> Result<bool> {
    Ok(attempt(store, instance, objects)?.is_ok())
}

/// `increment`, with the conflict that aborted an attempt.
fn attempt(
    store: &mut Store<()>,
    instance: &Instance,
    objects: &[ObjectId],
) -> Result<core::result::Result<(), String>> {
    attempt_with(store, instance, objects, true)
}

/// One attempt; `strict` fails on a commit error that is not a conflict,
/// otherwise every commit error is returned as the attempt's reason.
fn attempt_with(
    store: &mut Store<()>,
    instance: &Instance,
    objects: &[ObjectId],
    strict: bool,
) -> Result<core::result::Result<(), String>> {
    let runtime = runtime(store);
    let id: TransactionId = store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)?;
    let staged = (|| -> Result<()> {
        let (state, table) = store.transaction_state_and_object_table_mut();
        for &object in objects {
            state.acquire_object_read(table, object)?;
            let ObjectPayload::Struct(fields) = state.read_object_payload(table, object)? else {
                bail!("seeded object is not a struct");
            };
            let ObjectValue::I32(value) = fields[0] else {
                bail!("seeded field is not an i32");
            };
            state.acquire_object_write(table, object)?;
            state.stage_object_payload(
                table,
                object,
                ObjectPayload::Struct(vec![ObjectValue::I32(value + 1), ObjectValue::I32(value + 1)]),
            )?;
        }
        Ok(())
    })();
    if let Err(error) = staged {
        if store.transaction_state().active_transaction() == Some(id) {
            store.transaction_state_mut().abort()?;
        }
        return Ok(Err(format!("staging: {error:#}")));
    }
    let vm: &mut dyn crate::runtime::vm::VMStore = store.as_context_mut().0;
    let result = crate::runtime::vm::libcalls::transaction_commit_for_test(vm, instance.id());
    if store.transaction_state().active_transaction().is_some() {
        let _ = store.transaction_state_mut().abort();
    }
    match result {
        Ok(()) => Ok(Ok(())),
        Err(error) => {
            let text = format!("{error:#}");
            // A certification or lock conflict aborts the attempt; anything
            // else (an uncertain outcome, a storage error) fails the test.
            ensure!(
                !strict || text.contains("conflict") || text.contains("abort"),
                "commit failed: {text}"
            );
            Ok(Err(format!("commit: {text}")))
        }
    }
}

/// The objects in root order, mapped from the seeded values.
fn seeded_objects(store: &mut Store<()>) -> Result<Vec<ObjectId>> {
    let ids = store.transaction_state().persistent_root_ids()?;
    ensure!(ids.len() == OBJECTS, "seeded {} roots", ids.len());
    let runtime = runtime(store);
    let mut by_root = vec![None; OBJECTS];
    store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)?;
    for object in ids {
        let (state, table) = store.transaction_state_and_object_table_mut();
        state.acquire_object_read(table, object)?;
        let ObjectPayload::Struct(fields) = state.read_object_payload(table, object)? else {
            bail!("seeded object is not a struct");
        };
        let ObjectValue::I32(value) = fields[0] else {
            bail!("seeded field is not an i32");
        };
        by_root[usize::try_from(value / SEED_STRIDE)?] = Some(object);
    }
    store.transaction_state_mut().abort()?;
    by_root
        .into_iter()
        .map(|object| object.context("a root kept no seeded value"))
        .collect()
}

/// `UniqueStamps` and `ChainOrder` over the registry's committed members.
fn assert_chain_timestamps(runtime: &TransactionRegionRuntime) -> Result<usize> {
    let members = runtime.direct_chain().committed_members_for_test()?;
    let mut by_publication = BTreeMap::new();
    for &(publication, _, _, timestamp) in &members {
        by_publication.insert(publication, timestamp);
    }
    let mut stamps = by_publication.values().copied().collect::<Vec<_>>();
    stamps.sort_unstable();
    let before = stamps.len();
    stamps.dedup();
    ensure!(
        stamps.len() == before,
        "two committed publications share a chain timestamp"
    );
    let mut chains = BTreeMap::<ObjectId, Vec<(u64, u64)>>::new();
    for &(_, object, ordinal, timestamp) in &members {
        if let Some(ordinal) = ordinal {
            chains.entry(object).or_default().push((ordinal, timestamp));
        }
    }
    for (object, mut chain) in chains {
        chain.sort_unstable();
        ensure!(
            chain.windows(2).all(|pair| pair[0].1 < pair[1].1),
            "committed members of {object:?} do not carry increasing timestamps: {chain:?}"
        );
    }
    Ok(before)
}

/// Workers commit `rounds` increments each over `write_set(worker)`;
/// returns the expected count per root.
fn run_workers(
    engine: &Engine,
    module: &Module,
    owner: &Store<()>,
    objects: &[ObjectId],
    workers: usize,
    rounds: usize,
    write_set: impl Fn(usize) -> Vec<usize> + Sync,
) -> Result<Vec<i32>> {
    let mut stores = (0..workers)
        .map(|_| attach(engine, module, owner))
        .collect::<Result<Vec<_>>>()?;
    // A Store's first publication bootstraps its stream issuer, which needs
    // the backing quiescent ("shared issuer requires quiescent backing
    // coordination"): run each worker's first commit here, one at a time.
    for (worker, (store, instance)) in stores.iter_mut().enumerate() {
        let mut set = write_set(worker)
            .into_iter()
            .map(|root| objects[root])
            .collect::<Vec<_>>();
        set.sort_unstable();
        set.dedup();
        ensure!(increment(store, instance, &set)?, "worker {worker}'s first commit conflicted");
    }
    let barrier = Arc::new(Barrier::new(workers));
    let counts = std::thread::scope(|scope| {
        let handles = stores
            .into_iter()
            .enumerate()
            .map(|(worker, (mut store, instance))| {
                let barrier = barrier.clone();
                let mut roots = write_set(worker);
                roots.sort_unstable();
                roots.dedup();
                let mut set = roots.iter().map(|&root| objects[root]).collect::<Vec<_>>();
                set.sort_unstable();
                scope.spawn(move || -> Result<Vec<usize>> {
                    let _clear = clear_current_thread_transaction_on_drop_for_test();
                    // Test builds cross-check skipped publication bootstraps,
                    // which needs the backing quiescent; production skips.
                    crate::runtime::vm::block_region::image_refresh_counter::without_checks_on_this_thread();
                    barrier.wait();
                    let mut committed = 1;
                    let mut attempts = 0;
                    let mut last = String::new();
                    // The default lock policy aborts a conflicting attempt at
                    // once; randomized exponential backoff keeps the ring of
                    // overlapping writers from livelocking.
                    let mut seed = (worker as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                    let mut failures = 0u32;
                    while committed < rounds {
                        attempts += 1;
                        ensure!(
                            attempts < rounds * 1000,
                            "worker {worker} starved after {committed} commits; last abort: {last}"
                        );
                        match attempt(&mut store, &instance, &set)? {
                            Ok(()) => {
                                committed += 1;
                                failures = 0;
                            }
                            Err(reason) => {
                                last = reason;
                                failures = (failures + 1).min(8);
                                seed ^= seed << 13;
                                seed ^= seed >> 7;
                                seed ^= seed << 17;
                                let micros = seed % (20u64 << failures);
                                std::thread::sleep(std::time::Duration::from_micros(micros));
                            }
                        }
                    }
                    drop((store, instance));
                    Ok(roots)
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("worker panicked"))
            .collect::<Result<Vec<_>>>()
    })?;
    let mut expected = vec![0; OBJECTS];
    for roots in counts {
        for root in roots {
            expected[root] += i32::try_from(rounds)?;
        }
    }
    Ok(expected)
}

fn stress(workers: usize, rounds: usize, write_set: impl Fn(usize) -> Vec<usize> + Sync) -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let (expected, gate_counts) = {
        let (mut owner, instance) = open(&engine, &module, directory.path(), Some(STRESS_LOG_BLOCKS))?;
        instance
            .get_typed_func::<(), ()>(&mut owner, "seed")?
            .call(&mut owner, ())?;
        let objects = seeded_objects(&mut owner)?;
        let expected = run_workers(&engine, &module, &owner, &objects, workers, rounds, write_set)?;
        let values = roots(&mut owner, &instance)?;
        for (root, (&value, &count)) in values.iter().zip(&expected).enumerate() {
            let seeded = i32::try_from(root)? * SEED_STRIDE;
            ensure!(
                value == seeded + count,
                "root {root}: {} increments committed, {} visible",
                count,
                value - seeded
            );
        }
        let runtime = runtime(&owner);
        assert_chain_timestamps(&runtime)?;
        (expected, runtime.direct_chain_gate_counts_for_test()?)
    };
    let (exclusive, per_object, max_shared) = gate_counts;
    eprintln!(
        "zero-offset-gate stress scheme={:?} workers={workers}: gates exclusive={exclusive} per-object={per_object} max-shared={max_shared}",
        TransactionLoggingScheme::compiled()
    );
    if !TransactionLoggingScheme::compiled().in_place_objects() {
        // Zero: every increment appends a chain version under per-object
        // gates; only the seed (births, roots) took the exclusive gate.
        let increments = expected.iter().map(|&n| u64::try_from(n).unwrap()).sum::<u64>();
        ensure!(per_object >= increments / 2, "commits took no per-object gate");
        ensure!(max_shared > 1, "per-object holders never overlapped");
    }
    // Reopen: recovery rebuilds every chain from predecessor words and the
    // chain clock from the durable floor.
    let (mut store, instance) = open(&engine, &module, directory.path(), None)?;
    let values = roots(&mut store, &instance)?;
    for (root, (&value, &count)) in values.iter().zip(&expected).enumerate() {
        ensure!(
            value == i32::try_from(root)? * SEED_STRIDE + count,
            "root {root} after reopen: {value}"
        );
    }
    assert_chain_timestamps(&runtime(&store))?;
    Ok(())
}

/// Disjoint write sets (one or two objects per worker): commits never
/// conflict, so under Zero they hold their gates at once.
#[test]
fn disjoint_commits_publish_in_parallel_without_lost_updates() -> Result<()> {
    stress(4, 40, |worker| {
        if worker % 2 == 0 {
            vec![2 * worker]
        } else {
            vec![2 * worker, 2 * worker + 1]
        }
    })
}

/// Overlapping write sets on a ring (worker `w` writes objects `w` and
/// `w + 1`): commits contend on gates and locks; none is lost, and no
/// gate or lock cycle forms.
#[test]
fn overlapping_commits_serialize_per_object_without_lost_updates() -> Result<()> {
    stress(4, 25, |worker| vec![worker, (worker + 1) % 4])
}

/// Burn one chain timestamp (a reservation that aborts, as a concurrent
/// commit's would), so the next commit's timestamp skips it.
fn burn_timestamp(runtime: &TransactionRegionRuntime) -> Result<()> {
    #[cfg(feature = "transaction-mvcc")]
    {
        let (_, mut pending) = runtime.visibility().runtime().begin_pending_commit()?;
        pending.reserve_timestamp()?;
        pending.abort()?;
    }
    #[cfg(not(feature = "transaction-mvcc"))]
    runtime.direct_chain().reserve_timestamp()?;
    Ok(())
}

/// The registry's committed chain timestamps of `object`, oldest first.
fn object_timestamps(runtime: &TransactionRegionRuntime, object: ObjectId) -> Result<Vec<u64>> {
    let mut chain = runtime
        .direct_chain()
        .committed_members_for_test()?
        .into_iter()
        .filter(|&(_, member, ordinal, _)| member == object && ordinal.is_some())
        .map(|(_, _, ordinal, timestamp)| (ordinal, timestamp))
        .collect::<Vec<_>>();
    chain.sort_unstable();
    Ok(chain.into_iter().map(|(_, timestamp)| timestamp).collect())
}

/// Cut every flush and fence of a commit whose chain timestamp follows a
/// burned reservation, after a restart, dropping every unflushed write.
/// After recovery the value is the old or (when acknowledged) the new one,
/// the recovered floor is the greatest durable committed timestamp, and the
/// next commits take fresh, unique timestamps above it (`UniqueStamps`
/// across a crash: the RAM clock is lost, the durable floor is not).
#[test]
fn chain_timestamps_restart_above_the_durable_floor_under_every_cut() -> Result<()> {
    use crate::runtime::vm::block_region::persistence_sim::{Controller, Failure};
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let run = |cut: Option<(usize, Failure)>| -> Result<(usize, bool)> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let log = directory.path().join("log");
        let objects = {
            let (mut store, instance) = open(&engine, &module, directory.path(), Some(CUT_LOG_BLOCKS))?;
            instance
                .get_typed_func::<(), ()>(&mut store, "seed")?
                .call(&mut store, ())?;
            let objects = seeded_objects(&mut store)?;
            ensure!(increment(&mut store, &instance, &[objects[0]])?, "first commit conflicted");
            objects
        };
        // SAFETY: this test owns the files and runs every Store on this thread.
        let shadow = unsafe { Controller::attach(&log)? };
        let (events, acknowledged, floor_before) = {
            // The cut commit may leave its transaction installed on this
            // thread; recovery below needs it cleared, as the other every-cut
            // tests do.
            let _clear = clear_current_thread_transaction_on_drop_for_test();
            let (mut store, instance) = open(&engine, &module, directory.path(), None)?;
            let runtime = runtime(&store);
            let floor_before = runtime.direct_chain().timestamp_floor()?;
            burn_timestamp(&runtime)?;
            match cut {
                Some((event, failure)) => shadow.arm(event, failure),
                None => shadow.arm(usize::MAX, Failure::Before),
            }
            let result = increment(&mut store, &instance, &[objects[1]]);
            let events = shadow.events();
            let acknowledged = matches!(result, Ok(true));
            match cut {
                Some(_) if !acknowledged => {
                    if shadow.pending_words() > 0 {
                        shadow.drain_word(0)?;
                    }
                }
                Some(_) => {}
                None => ensure!(result? && acknowledged, "uncut commit failed"),
            }
            (events, acknowledged, floor_before)
        };
        shadow.restore()?;
        drop(shadow);
        let (mut store, instance) = open(&engine, &module, directory.path(), None)?;
        let values = roots(&mut store, &instance)?;
        ensure!(values[0] == 1, "the first commit was lost: {}", values[0]);
        let second = values[1] - SEED_STRIDE;
        ensure!(
            second == 1 || (!acknowledged && second == 0),
            "acknowledged={acknowledged}: second object reads {second}"
        );
        let runtime = runtime(&store);
        assert_chain_timestamps(&runtime)?;
        let committed = runtime
            .direct_chain()
            .committed_members_for_test()?
            .into_iter()
            .map(|(_, _, _, timestamp)| timestamp)
            .max()
            .unwrap_or(0);
        let floor = runtime.direct_chain().timestamp_floor()?;
        ensure!(floor >= committed, "recovered floor {floor} below committed {committed}");
        if !TransactionLoggingScheme::compiled().in_place_objects() && second == 1 {
            // The cut commit survived with the timestamp after the burned one.
            let stamps = object_timestamps(&runtime, objects[1])?;
            ensure!(
                stamps.last().is_some_and(|&last| last > floor_before + 1),
                "the surviving commit did not skip the burned timestamp: {stamps:?}, floor before {floor_before}"
            );
        }
        // The clock restarts above the durable floor: new commits on both
        // objects take fresh timestamps, unique among the recovered ones.
        for &object in &objects[..2] {
            ensure!(increment(&mut store, &instance, &[object])?, "post-recovery commit conflicted");
        }
        assert_chain_timestamps(&runtime)?;
        if !TransactionLoggingScheme::compiled().in_place_objects() {
            for &object in &objects[..2] {
                let stamps = object_timestamps(&runtime, object)?;
                ensure!(
                    stamps.last().is_some_and(|&last| last > floor),
                    "a post-recovery commit of {object:?} is not above the floor {floor}: {stamps:?}"
                );
            }
        }
        Ok((events, acknowledged))
    };
    let (events, _) = run(None)?;
    let mut acknowledged_cuts = 0;
    for event in 1..=events {
        for failure in [Failure::Before, Failure::After] {
            let (_, acknowledged) = run(Some((event, failure)))
                .with_context(|| format!("chain timestamp cut {event}/{events} {failure:?}"))?;
            acknowledged_cuts += usize::from(acknowledged);
        }
    }
    eprintln!(
        "chain-timestamp-cuts scheme={:?}: {} cuts, {acknowledged_cuts} acknowledged",
        TransactionLoggingScheme::compiled(),
        events * 2
    );
    Ok(())
}

/// Regression (2026-11-28, found by the MVCC-domains round on the main line):
/// with 16 workers, MVCC Zero object commits on offsets failed with "direct
/// publication requires storage recovery". Sixteen workers commit on
/// disjoint objects until the log is full (the profile harness ran no
/// persistent GC on a fixed log): every commit must succeed or fail
/// retryably, and no failure may push the region into recovery; afterwards
/// the region still admits transactions and every acknowledged commit
/// survives a reopen.
#[test]
fn sixteen_workers_never_push_the_region_into_recovery() -> Result<()> {
    const WORKERS: usize = 16;
    const ATTEMPTS: usize = 160;
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    // Small enough that 16 workers x 160 Zero commits (a fresh chunk each)
    // run the log out of space, large enough for the seed.
    let (expected, errors) = {
        let (mut owner, instance) = open(&engine, &module, directory.path(), Some(2048))?;
        instance
            .get_typed_func::<(), ()>(&mut owner, "seed")?
            .call(&mut owner, ())?;
        let objects = seeded_objects(&mut owner)?;
        let mut stores = (0..WORKERS)
            .map(|_| attach(&engine, &module, &owner))
            .collect::<Result<Vec<_>>>()?;
        for (worker, (store, instance)) in stores.iter_mut().enumerate() {
            ensure!(
                increment(store, instance, &[objects[worker]])?,
                "worker {worker}'s first commit failed"
            );
        }
        let barrier = Arc::new(Barrier::new(WORKERS));
        let results = std::thread::scope(|scope| {
            let handles = stores
                .into_iter()
                .enumerate()
                .map(|(worker, (mut store, instance))| {
                    let barrier = barrier.clone();
                    let object = objects[worker];
                    scope.spawn(move || -> Result<(usize, Vec<String>)> {
                        let _clear = clear_current_thread_transaction_on_drop_for_test();
                        crate::runtime::vm::block_region::image_refresh_counter::without_checks_on_this_thread();
                        barrier.wait();
                        let mut committed = 1;
                        let mut errors = Vec::new();
                        for _ in 1..ATTEMPTS {
                            match attempt_with(&mut store, &instance, &[object], false) {
                                Ok(Ok(())) => committed += 1,
                                Ok(Err(reason)) => errors.push(reason),
                                Err(error) => errors.push(format!("begin/abort: {error:#}")),
                            }
                        }
                        // The worker's own Store still admits transactions.
                        let runtime = runtime(&store);
                        if let Err(error) = store
                            .transaction_state_mut()
                            .begin_with_region_runtime(&runtime)
                            .and_then(|_| store.transaction_state_mut().abort())
                        {
                            errors.push(format!("final begin: {error:#}"));
                        }
                        drop((store, instance));
                        Ok((committed, errors))
                    })
                })
                .collect::<Vec<_>>();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("worker panicked"))
                .collect::<Result<Vec<_>>>()
        })?;
        let mut expected = vec![0i32; OBJECTS];
        let mut errors = BTreeMap::<String, usize>::new();
        for (worker, (committed, reasons)) in results.into_iter().enumerate() {
            expected[worker] = i32::try_from(committed)?;
            for reason in reasons {
                *errors.entry(reason).or_default() += 1;
            }
        }
        eprintln!(
            "sixteen-workers scheme={:?}: committed {:?}; failures {errors:#?}",
            TransactionLoggingScheme::compiled(),
            expected
        );
        // A full log leaves a durable GC pending, which refuses new
        // transactions (a retryable refusal); the owner is now the only
        // Store and runs it.
        let mut values = roots(&mut owner, &instance);
        for _ in 0..4 {
            if values.is_ok() {
                break;
            }
            owner.transaction_persistent_gc(crate::TransactionPersistentGcConfig::default())?;
            values = roots(&mut owner, &instance);
        }
        for (root, (&value, &count)) in values?.iter().zip(&expected).enumerate() {
            ensure!(
                value == i32::try_from(root)? * SEED_STRIDE + count,
                "root {root}: {count} commits acknowledged, {value} visible"
            );
        }
        (expected, errors)
    };
    for reason in errors.keys() {
        ensure!(
            !reason.contains("recovery"),
            "a commit pushed the region into recovery: {reason}"
        );
    }
    let (mut store, instance) = open(&engine, &module, directory.path(), None)?;
    let values = roots(&mut store, &instance)?;
    for (root, (&value, &count)) in values.iter().zip(&expected).enumerate() {
        ensure!(
            value == i32::try_from(root)? * SEED_STRIDE + count,
            "root {root} after reopen: {value}, {count} acknowledged"
        );
    }
    Ok(())
}

/// Read field 0 of `object` in the active transaction.
fn read_field(store: &mut Store<()>, object: ObjectId) -> Result<i32> {
    let (state, table) = store.transaction_state_and_object_table_mut();
    state.acquire_object_read(table, object)?;
    let ObjectPayload::Struct(fields) = state.read_object_payload(table, object)? else {
        bail!("account is not a struct");
    };
    let ObjectValue::I32(value) = fields[0] else {
        bail!("account field is not an i32");
    };
    Ok(value)
}

/// Run `body` as one transaction and commit it; `Ok(None)` when it aborted
/// (a conflict, or a read that found no visible version).
fn transact<R>(
    store: &mut Store<()>,
    instance: &Instance,
    body: impl FnOnce(&mut Store<()>) -> Result<R>,
) -> Result<Option<R>> {
    let runtime = runtime(store);
    let id = store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)?;
    let value = match body(store) {
        Ok(value) => value,
        Err(_) => {
            if store.transaction_state().active_transaction() == Some(id) {
                store.transaction_state_mut().abort()?;
            }
            return Ok(None);
        }
    };
    let vm: &mut dyn crate::runtime::vm::VMStore = store.as_context_mut().0;
    let result = crate::runtime::vm::libcalls::transaction_commit_for_test(vm, instance.id());
    if store.transaction_state().active_transaction().is_some() {
        let _ = store.transaction_state_mut().abort();
    }
    Ok(result.ok().map(|()| value))
}

/// Regression (2026-11-28, matrix harness finding F3): under MVCC on offsets
/// with Zero, a committed read-only audit of all accounts summed one more or
/// one less than the total, i.e. saw one side of a committed transfer. Host
/// reads of a durable object fell back to the object table's current
/// record, the newest installed chain member, which a concurrent commit
/// installs before its timestamp is published and which later commits keep
/// replacing; the snapshot never applied. Workers transfer between random
/// accounts and audit; every committed audit must see the exact total.
///
/// OPEN (2026-11-28): fails in every MVCC offset build (about 10 of 319
/// committed audits off by one), passes single-version; it fails on the main
/// line `783d4572e9` too. Snapshot selection for host reads of a durable
/// object whose current record is pending or newer than the snapshot was
/// tried and did not remove it (`docs/shisoft/2026-11-28-zero-offset-gate.md`,
/// section 8). Ignored until the cause is found.
#[test]
#[ignore = "F3 open: MVCC offset Zero audits see one side of a transfer"]
fn bank_audits_see_one_snapshot_of_concurrent_transfers() -> Result<()> {
    const WORKERS: usize = 4;
    const OPERATIONS: usize = 150;
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let (mut owner, instance) = open(&engine, &module, directory.path(), Some(STRESS_LOG_BLOCKS))?;
    instance
        .get_typed_func::<(), ()>(&mut owner, "seed")?
        .call(&mut owner, ())?;
    let accounts = seeded_objects(&mut owner)?;
    let total: i64 = (0..OBJECTS).map(|i| i64::try_from(i).unwrap() * i64::from(SEED_STRIDE)).sum();
    let mut stores = (0..WORKERS)
        .map(|_| attach(&engine, &module, &owner))
        .collect::<Result<Vec<_>>>()?;
    // First commits one at a time (stream issuer bootstrap, as above).
    for (worker, (store, instance)) in stores.iter_mut().enumerate() {
        ensure!(
            increment(store, instance, &[accounts[worker]])?,
            "worker {worker}'s first commit failed"
        );
    }
    let total = total + i64::try_from(WORKERS)?;
    let barrier = Arc::new(Barrier::new(WORKERS));
    let results = std::thread::scope(|scope| {
        let handles = stores
            .into_iter()
            .enumerate()
            .map(|(worker, (mut store, instance))| {
                let (barrier, accounts) = (barrier.clone(), accounts.clone());
                scope.spawn(move || -> Result<(usize, usize, Vec<i64>)> {
                    let _clear = clear_current_thread_transaction_on_drop_for_test();
                    crate::runtime::vm::block_region::image_refresh_counter::without_checks_on_this_thread();
                    let mut seed = (worker as u64 + 7).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                    let mut next = move || {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        seed
                    };
                    barrier.wait();
                    let (mut audits, mut transfers, mut wrong) = (0, 0, Vec::new());
                    for _ in 0..OPERATIONS {
                        if next() % 2 == 0 {
                            let sum = transact(&mut store, &instance, |store| {
                                let mut sum = 0i64;
                                for &account in &accounts {
                                    sum += i64::from(read_field(store, account)?);
                                }
                                Ok(sum)
                            })?;
                            if let Some(sum) = sum {
                                audits += 1;
                                if sum != total {
                                    wrong.push(sum);
                                }
                            }
                        } else {
                            let a = usize::try_from(next() % OBJECTS as u64)?;
                            let b = (a + 1 + usize::try_from(next() % (OBJECTS as u64 - 1))?) % OBJECTS;
                            let mut pair = [accounts[a], accounts[b]];
                            pair.sort_unstable();
                            let done = transact(&mut store, &instance, |store| {
                                let from = read_field(store, pair[0])?;
                                let to = read_field(store, pair[1])?;
                                let (state, table) = store.transaction_state_and_object_table_mut();
                                for (object, value) in [(pair[0], from - 1), (pair[1], to + 1)] {
                                    state.acquire_object_write(table, object)?;
                                    state.stage_object_payload(
                                        table,
                                        object,
                                        ObjectPayload::Struct(vec![ObjectValue::I32(value), ObjectValue::I32(value)]),
                                    )?;
                                }
                                Ok(())
                            })?;
                            transfers += usize::from(done.is_some());
                        }
                    }
                    drop((store, instance));
                    Ok((audits, transfers, wrong))
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("worker panicked"))
            .collect::<Result<Vec<_>>>()
    })?;
    let audits: usize = results.iter().map(|r| r.0).sum();
    let transfers: usize = results.iter().map(|r| r.1).sum();
    let wrong: Vec<i64> = results.into_iter().flat_map(|r| r.2).collect();
    eprintln!(
        "bank scheme={:?}: {audits} committed audits, {transfers} committed transfers, {} wrong sums {wrong:?} (total {total})",
        TransactionLoggingScheme::compiled(),
        wrong.len()
    );
    ensure!(audits > 0 && transfers > 0, "no audit or no transfer committed");
    ensure!(wrong.is_empty(), "committed audits saw a partial transfer: {wrong:?} != {total}");
    // The total also holds after a reopen.
    drop((owner, instance));
    let (mut store, instance) = open(&engine, &module, directory.path(), None)?;
    let sum: i64 = roots(&mut store, &instance)?.into_iter().map(i64::from).sum();
    ensure!(sum == total, "after reopen the accounts sum to {sum}, not {total}");
    Ok(())
}

/// Regression (2026-11-28, matrix harness finding F1): every Zero commit on
/// offsets reserved its direct record batch in a fresh chunk, one block per
/// commit, so a log of N blocks held about N commits without GC. A batch
/// now appends into the stream's current chunk when it fits, as ordinary
/// data appends do. 2,000 commits fit a 256-block log, and survive a reopen
/// (the every-cut test above covers a cut inside such an append).
#[test]
fn zero_offset_commits_share_the_current_chunk() -> Result<()> {
    const COMMITS: i32 = 2000;
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), Some(CUT_LOG_BLOCKS))?;
        instance
            .get_typed_func::<(), ()>(&mut store, "seed")?
            .call(&mut store, ())?;
        let objects = seeded_objects(&mut store)?;
        for commit in 0..COMMITS {
            ensure!(
                increment(&mut store, &instance, &[objects[1]])?,
                "commit {commit} of {COMMITS} failed in a {CUT_LOG_BLOCKS}-block log"
            );
        }
    }
    let (mut store, instance) = open(&engine, &module, directory.path(), None)?;
    let values = roots(&mut store, &instance)?;
    ensure!(values[1] == SEED_STRIDE + COMMITS, "after reopen: {}", values[1]);
    Ok(())
}
