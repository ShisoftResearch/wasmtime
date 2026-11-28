//! Object cells of the comparison matrix
//! (`docs/shisoft/2026-11-28-comparison-matrix-harness.md`): transactions
//! over persistent structs, committed through the production commit driver
//! (`transaction_commit_for_test`, which runs `CommitDriver::commit` under
//! either visibility). Linear-memory cells commit through the benchmark's
//! tmemory kernels, where Zero and Undo are the same code (cost model,
//! section 3.3); objects are where the logging schemes differ.
//!
//! Built as `logging_cost_profile_tests.rs` builds its region: one Store
//! creates the storage and seeds `OBJECTS` structs of two `i32` fields, one
//! persistent root each. Every worker is a Store of its own on that region:
//! worker 0 is the creating Store, the others attach to its runtime
//! (`adopt_shared_runtime_for_test`). Concurrency control lives in the shared
//! region runtime, so workers share no lock of the benchmark's.
//!
//! Both fields of an object always hold the same value; a read that sees them
//! differ is a torn read. Each logical operation is a read-only transaction
//! with probability `read_ratio_percent`, else the workload's write
//! transaction. Every committed transaction checks what it read (below), and
//! the cell checks the final state; a violation fails the cell with an error
//! that starts with `invariant violated`.
//!
//! | workload | write transaction | read transaction | checks |
//! |---|---|---|---|
//! | disjoint-writes | increment the worker's own object | 8 random objects | no torn read; a worker never reads an object older than it read before; final object `w` = worker `w`'s write commits |
//! | hot-key | increment object 0 | object 0 and 7 random | as above; final object 0 = all write commits (no lost update) |
//! | bank | move 1 between two random accounts | audit every account | no torn read; every audit and the final state sum to the initial total |
//! | write-skew | on a random pair, clear its own side if the other is set, else set its own | one random pair | no committed read and no final state of a pair is (0, 0) |
//!
//! Persistent GC (`gc`): a Store-level `transaction_persistent_gc` call every
//! `gc_commit_interval` write commits of the worker. The runtime admits a
//! durable GC call only with exactly one attached Store, so a cell with GC on
//! has one worker (`config::cell_disposition`).

use super::config::{
    BackendKind, BenchmarkRequest, CellSpec, PMEM_DIRECTORY_ENV, PMEM_LOG_BLOCKS_ENV, WorkloadKind,
};
use super::metrics::{CellAggregateInput, CellMetrics, GcMetrics, WorkerMetrics};
use super::record::{CellRecord, SCHEMA_VERSION};
use super::runner::{
    CellPhases, WorkerJob, WorkerReport, cell_failure, checked_deadline, in_place_metrics_between,
    mvcc_gc_metrics_between, retry_delay, supervise_jobs, version_metrics_between,
};
use super::storage::{
    AttemptOutcome, CONFLICT_MARKERS, runtime_version_counter_snapshot, validate_runtime_lifecycle,
};
use super::workload::DeterministicRng;
use crate::prelude::*;
use crate::runtime::transaction::{
    GcMvccMode, ObjectId, ObjectPayload, ObjectValue, TransactionId, TransactionRegionRuntime,
    clear_current_thread_transaction_on_drop_for_test,
};
use crate::{
    AsContextMut, Config, Engine, Instance, Module, Store, TransactionComponentConfig,
    TransactionPersistentGcConfig, TransactionStorageConfig, TransactionStorageMode,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const OBJECTS: usize = 64;
const READS_PER_SAMPLE: usize = 8;
const HOT_OBJECT: usize = 0;
const WRITE_SKEW_PAIRS: usize = 8;
const BANK_INITIAL_BALANCE: i32 = 1_000;
const DEFAULT_LOG_BLOCKS: u32 = 4096;

/// Whole-cell GC accounting of the last object cell run on this thread
/// (warm-up and measurement), for the tests: the measured `GcMetrics` count
/// only calls inside the measurement window, and one call can outlast that
/// window in a debug build, so a check on them alone depends on timing.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
struct CellGcTotals {
    calls: u64,
    write_commits: u64,
}

#[cfg(test)]
std::thread_local! {
    static LAST_CELL_GC_TOTALS: std::cell::Cell<Option<CellGcTotals>> =
        const { std::cell::Cell::new(None) };
    /// A test's watchdog grace for the cells it runs on this thread, in
    /// place of the timed cell's (`run_object_cell`).
    static CELL_GRACE_FOR_TEST: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

fn program() -> String {
    let mut wat =
        String::from("(module\n  (type $N (tstruct (field (mut i32)) (field (mut i32))))\n");
    for index in 0..OBJECTS {
        wat.push_str(&format!(
            "  (pglobal $r{index} (mut (tref null $N)) (tref.null $N))\n"
        ));
    }
    wat.push_str("  (tfunc (export \"seed\") (param i32)\n");
    for index in 0..OBJECTS {
        wat.push_str(&format!(
            "    (tglobal.set $r{index} (tstruct.new $N (local.get 0) (local.get 0)))\n"
        ));
    }
    wat.push_str("  ))\n");
    wat
}

fn initial_value(workload: WorkloadKind) -> i32 {
    match workload {
        WorkloadKind::Bank => BANK_INITIAL_BALANCE,
        WorkloadKind::WriteSkew => 1,
        _ => 0,
    }
}

fn shared_runtime(store: &Store<()>) -> Result<TransactionRegionRuntime> {
    store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .cloned()
        .context("a persistent benchmark Store has a shared runtime")
}

/// One worker's Store and the instance its commits name.
struct ObjectWorkerStore {
    store: Store<()>,
    instance: Instance,
}

impl ObjectWorkerStore {
    fn attach(engine: &Engine, module: &Module, owner: &Store<()>) -> Result<Self> {
        let mut store = Store::new(engine, ());
        store.adopt_shared_runtime_for_test(shared_runtime(owner)?)?;
        store
            .transaction_object_table_mut()
            .install_recovered_type_layouts(owner.transaction_object_table().type_layouts())?;
        store.set_transaction_persistent_gc_schedule(None)?;
        let instance = Instance::new(&mut store, module, &[])?;
        Ok(Self { store, instance })
    }

    /// Run `body` as one transaction and commit it through the production
    /// commit driver. The transaction is begun suspended and restored around
    /// its accesses and its commit, as a guest call boundary does
    /// (`logging_cost_profile_tests.rs`).
    fn transaction<T>(
        &mut self,
        body: impl FnOnce(&mut Accesses<'_>) -> Result<T>,
    ) -> Result<AttemptOutcome<T>> {
        let runtime = shared_runtime(&self.store)?;
        let id: TransactionId = self
            .store
            .transaction_state_mut()
            .begin_with_region_runtime(&runtime)?;
        self.store.transaction_state_mut().restore_transaction(None)?;
        self.store
            .transaction_state_mut()
            .restore_transaction(Some(id))?;
        let result = (|| {
            let value = {
                let (state, table) = self.store.transaction_state_and_object_table_mut();
                body(&mut Accesses { state, table })?
            };
            let vm: &mut dyn crate::runtime::vm::VMStore = self.store.as_context_mut().0;
            crate::runtime::vm::libcalls::transaction_commit_for_test(vm, self.instance.id())?;
            Ok(value)
        })();
        match result {
            Ok(value) => {
                ensure!(
                    self.store.transaction_state().active_transaction().is_none(),
                    "a committed benchmark transaction is still active"
                );
                Ok(AttemptOutcome::Committed(value))
            }
            Err(error) => {
                let message = format!("{error:#}");
                let conflict = CONFLICT_MARKERS
                    .iter()
                    .any(|marker| message.contains(marker));
                let state = self.store.transaction_state_mut();
                // A conflict restart keeps its age under wait-die and
                // wound-wait, as on the runtime's conflict exits.
                if conflict {
                    state.note_conflict_restart();
                }
                let cleanup = if state.active_transaction().is_some() {
                    state.abort()
                } else {
                    Ok(())
                };
                match (conflict, cleanup) {
                    (true, Ok(())) => Ok(AttemptOutcome::Conflict),
                    (_, Ok(())) => Err(error),
                    (_, Err(cleanup)) => Err(error.context(format!(
                        "and the benchmark transaction failed to abort: {cleanup:#}"
                    ))),
                }
            }
        }
    }
}

/// The object accesses of one transaction.
struct Accesses<'a> {
    state: &'a mut crate::runtime::transaction::TransactionState,
    table: &'a mut crate::runtime::transaction::ObjectTable,
}

impl Accesses<'_> {
    fn read(&mut self, object: ObjectId) -> Result<i32> {
        self.state.acquire_object_read(self.table, object)?;
        match self.state.read_object_payload(self.table, object)? {
            ObjectPayload::Struct(fields) => match fields.as_slice() {
                [ObjectValue::I32(first), ObjectValue::I32(second)] => {
                    ensure!(
                        first == second,
                        "invariant violated: torn read of object {object:?}: fields {first} and {second}"
                    );
                    Ok(*first)
                }
                other => bail!("benchmark object {object:?} has unexpected fields {other:?}"),
            },
            other => bail!("benchmark object {object:?} is not a struct: {other:?}"),
        }
    }

    fn write(&mut self, object: ObjectId, value: i32) -> Result<()> {
        self.state.acquire_object_write(self.table, object)?;
        self.state
            .stage_object_payload(
                self.table,
                object,
                ObjectPayload::Struct(vec![ObjectValue::I32(value), ObjectValue::I32(value)]),
            )
            .map(drop)
    }
}

/// A logical operation, drawn before its first attempt so that every retry
/// repeats it.
#[derive(Clone, Copy, Debug)]
enum Operation {
    ReadSample([usize; READS_PER_SAMPLE]),
    Audit,
    ReadPair(usize),
    Increment(usize),
    Transfer { from: usize, to: usize },
    Skew { pair: usize, role: usize },
}

/// What a committed operation read and wrote.
#[derive(Debug, Default)]
struct Effect {
    reads: Vec<(usize, i32)>,
    writes: u64,
}

struct ObjectCell {
    workload: WorkloadKind,
    read_ratio_percent: u8,
    workers: usize,
    ids: Vec<ObjectId>,
}

impl ObjectCell {
    fn draw(&self, worker: usize, rng: &mut DeterministicRng) -> Operation {
        let read = rng.next_u64() % 100 < u64::from(self.read_ratio_percent);
        let random_object = |rng: &mut DeterministicRng| (rng.next_u64() % OBJECTS as u64) as usize;
        match (self.workload, read) {
            (WorkloadKind::DisjointWrites, true) => {
                Operation::ReadSample(core::array::from_fn(|_| random_object(rng)))
            }
            (WorkloadKind::HotKey, true) => Operation::ReadSample(core::array::from_fn(|index| {
                if index == 0 {
                    HOT_OBJECT
                } else {
                    random_object(rng)
                }
            })),
            (WorkloadKind::Bank, true) => Operation::Audit,
            (WorkloadKind::WriteSkew, true) => {
                Operation::ReadPair((rng.next_u64() % WRITE_SKEW_PAIRS as u64) as usize)
            }
            (WorkloadKind::DisjointWrites, false) => Operation::Increment(worker),
            (WorkloadKind::HotKey, false) => Operation::Increment(HOT_OBJECT),
            (WorkloadKind::Bank, false) => {
                let from = random_object(rng);
                let offset = 1 + (rng.next_u64() % (OBJECTS as u64 - 1)) as usize;
                Operation::Transfer {
                    from,
                    to: (from + offset) % OBJECTS,
                }
            }
            (WorkloadKind::WriteSkew, false) => Operation::Skew {
                pair: (rng.next_u64() % WRITE_SKEW_PAIRS as u64) as usize,
                role: (rng.next_u64() % 2) as usize,
            },
            (WorkloadKind::ReadOnly, _) => unreachable!("object cells have no read-only workload"),
        }
    }

    fn execute(&self, operation: Operation, access: &mut Accesses<'_>) -> Result<Effect> {
        let ids = &self.ids;
        let mut effect = Effect::default();
        match operation {
            Operation::ReadSample(objects) => {
                for object in objects {
                    effect.reads.push((object, access.read(ids[object])?));
                }
            }
            Operation::Audit => {
                for object in 0..OBJECTS {
                    effect.reads.push((object, access.read(ids[object])?));
                }
            }
            Operation::ReadPair(pair) => {
                for object in [2 * pair, 2 * pair + 1] {
                    effect.reads.push((object, access.read(ids[object])?));
                }
            }
            Operation::Increment(object) => {
                let value = access.read(ids[object])?;
                effect.reads.push((object, value));
                access.write(
                    ids[object],
                    value
                        .checked_add(1)
                        .context("benchmark object counter overflow")?,
                )?;
                effect.writes = 1;
            }
            Operation::Transfer { from, to } => {
                let source = access.read(ids[from])?;
                let target = access.read(ids[to])?;
                access.write(ids[from], source.wrapping_sub(1))?;
                access.write(ids[to], target.wrapping_add(1))?;
                effect.writes = 2;
            }
            Operation::Skew { pair, role } => {
                let objects = [2 * pair, 2 * pair + 1];
                let values = [access.read(ids[objects[0]])?, access.read(ids[objects[1]])?];
                effect.reads = vec![(objects[0], values[0]), (objects[1], values[1])];
                let (own, other) = (values[role], values[1 - role]);
                if own == 1 && other == 1 {
                    access.write(ids[objects[role]], 0)?;
                    effect.writes = 1;
                } else if own == 0 {
                    access.write(ids[objects[role]], 1)?;
                    effect.writes = 1;
                }
            }
        }
        Ok(effect)
    }

    /// The checks on what one committed operation read.
    fn check_reads(
        &self,
        operation: Operation,
        effect: &Effect,
        last_seen: &mut [i32],
    ) -> Result<()> {
        match self.workload {
            // Counters only grow, and a worker's later transaction must not
            // see an older committed state than its earlier one did.
            WorkloadKind::DisjointWrites | WorkloadKind::HotKey => {
                for &(object, value) in &effect.reads {
                    ensure!(
                        value >= last_seen[object],
                        "invariant violated: object {object} read {value} after an earlier transaction of this worker read {} ({operation:?})",
                        last_seen[object]
                    );
                    last_seen[object] = value;
                }
            }
            WorkloadKind::Bank => {
                if matches!(operation, Operation::Audit) {
                    let total = effect.reads.iter().map(|(_, value)| i64::from(*value)).sum::<i64>();
                    let expected = i64::from(BANK_INITIAL_BALANCE) * OBJECTS as i64;
                    ensure!(
                        total == expected,
                        "invariant violated: committed audit summed {total}, expected {expected}"
                    );
                }
            }
            WorkloadKind::WriteSkew => {
                for pair in effect.reads.chunks(2) {
                    let values = pair.iter().map(|(_, value)| *value).collect::<Vec<_>>();
                    ensure!(
                        values.iter().all(|value| *value == 0 || *value == 1),
                        "invariant violated: write-skew values {values:?} are not 0 or 1"
                    );
                    ensure!(
                        values != [0, 0],
                        "invariant violated: a committed transaction read write-skew pair {} as (0, 0) ({operation:?})",
                        pair[0].0 / 2
                    );
                }
            }
            WorkloadKind::ReadOnly => unreachable!("object cells have no read-only workload"),
        }
        Ok(())
    }

    /// The checks on the state after every worker stopped.
    fn check_final(&self, values: &[i32], write_commits: &[u64]) -> Result<()> {
        ensure!(values.len() == OBJECTS, "final read returned {} objects", values.len());
        match self.workload {
            WorkloadKind::DisjointWrites => {
                for (object, value) in values.iter().enumerate() {
                    let expected = write_commits.get(object).copied().unwrap_or(0);
                    ensure!(
                        i64::from(*value) == expected as i64,
                        "invariant violated: object {object} holds {value}, but its worker committed {expected} increments"
                    );
                }
            }
            WorkloadKind::HotKey => {
                let expected = write_commits.iter().sum::<u64>();
                ensure!(
                    i64::from(values[HOT_OBJECT]) == expected as i64,
                    "invariant violated: hot object holds {}, but {expected} increments committed (lost update)",
                    values[HOT_OBJECT]
                );
                for (object, value) in values.iter().enumerate().skip(1) {
                    ensure!(
                        *value == 0,
                        "invariant violated: unwritten object {object} holds {value}"
                    );
                }
            }
            WorkloadKind::Bank => {
                let total = values.iter().map(|value| i64::from(*value)).sum::<i64>();
                let expected = i64::from(BANK_INITIAL_BALANCE) * OBJECTS as i64;
                ensure!(
                    total == expected,
                    "invariant violated: final balances sum to {total}, expected {expected}"
                );
            }
            WorkloadKind::WriteSkew => {
                for pair in 0..WRITE_SKEW_PAIRS {
                    let pair_values = [values[2 * pair], values[2 * pair + 1]];
                    ensure!(
                        pair_values != [0, 0] && pair_values.iter().all(|v| *v == 0 || *v == 1),
                        "invariant violated: final write-skew pair {pair} is {pair_values:?}"
                    );
                }
                for (object, value) in values.iter().enumerate().skip(2 * WRITE_SKEW_PAIRS) {
                    ensure!(
                        *value == 1,
                        "invariant violated: unwritten object {object} holds {value}"
                    );
                }
            }
            WorkloadKind::ReadOnly => unreachable!("object cells have no read-only workload"),
        }
        let _ = self.workers;
        Ok(())
    }
}

/// Persistent GC inside a cell with GC on: a Store-level call every
/// `interval` write commits of the (only) worker.
struct GcCadence {
    interval: u64,
    since: u64,
    measured: GcMetrics,
    /// Every call of the cell, measured or not (`CellGcTotals`).
    #[cfg(test)]
    calls: u64,
}

impl GcCadence {
    fn after_write_commits(
        &mut self,
        store: &mut Store<()>,
        writes: u64,
        measuring: bool,
    ) -> Result<()> {
        self.since = self.since.saturating_add(writes);
        if self.since < self.interval {
            return Ok(());
        }
        self.since = 0;
        let started = Instant::now();
        store
            .transaction_persistent_gc(TransactionPersistentGcConfig::default())
            .context("benchmark persistent GC call failed")?;
        #[cfg(test)]
        {
            self.calls += 1;
        }
        let elapsed = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        if measuring {
            self.measured.barriers += 1;
            self.measured.total_ns = self.measured.total_ns.saturating_add(elapsed);
            self.measured.max_pause_ns = self.measured.max_pause_ns.max(elapsed);
        }
        Ok(())
    }
}

#[derive(Default)]
struct PhaseOutcome {
    metrics: WorkerMetrics,
    write_commits: u64,
}

struct WorkerLoop<'a> {
    cell: &'a ObjectCell,
    index: usize,
    rng: DeterministicRng,
    last_seen: Vec<i32>,
    cancelled: &'a AtomicBool,
    progress: &'a AtomicU64,
    gc: Option<GcCadence>,
}

impl WorkerLoop<'_> {
    fn run_until(
        &mut self,
        worker: &mut ObjectWorkerStore,
        deadline: Instant,
        measuring: bool,
    ) -> Result<PhaseOutcome> {
        let mut outcome = PhaseOutcome::default();
        while Instant::now() < deadline && !self.cancelled.load(Ordering::Acquire) {
            let operation = self.cell.draw(self.index, &mut self.rng);
            let started = Instant::now();
            let mut consecutive_aborts = 0u32;
            let effect = loop {
                ensure!(
                    !self.cancelled.load(Ordering::Acquire),
                    "benchmark cell cancelled during logical operation"
                );
                match worker.transaction(|access| self.cell.execute(operation, access))? {
                    AttemptOutcome::Committed(effect) => break effect,
                    AttemptOutcome::Conflict => {
                        outcome.metrics.record_conflict()?;
                        let delay = retry_delay(&mut self.rng, consecutive_aborts);
                        consecutive_aborts = consecutive_aborts.saturating_add(1);
                        thread::sleep(delay);
                    }
                }
            };
            outcome.metrics.record_commit(started.elapsed())?;
            self.cell
                .check_reads(operation, &effect, &mut self.last_seen)?;
            outcome.write_commits += u64::from(effect.writes != 0);
            if let Some(gc) = self.gc.as_mut() {
                if effect.writes != 0 {
                    gc.after_write_commits(&mut worker.store, 1, measuring)?;
                }
            }
            self.progress.fetch_add(1, Ordering::Release);
        }
        Ok(outcome)
    }
}

fn read_all(cell: &ObjectCell, worker: &mut ObjectWorkerStore) -> Result<Vec<i32>> {
    loop {
        match worker.transaction(|access| {
            (0..OBJECTS)
                .map(|object| access.read(cell.ids[object]))
                .collect::<Result<Vec<_>>>()
        })? {
            AttemptOutcome::Committed(values) => return Ok(values),
            AttemptOutcome::Conflict => thread::sleep(Duration::from_micros(10)),
        }
    }
}

fn gc_policy_mode(runtime: &TransactionRegionRuntime) -> Result<&'static str> {
    Ok(match runtime.persistent_gc_mode_for_test()? {
        GcMvccMode::CurrentStateOnly => "current-state-only",
        GcMvccMode::MvccCompliant => "mvcc-compliant",
    })
}

pub(super) fn run_object_cell(request: &BenchmarkRequest, spec: &CellSpec) -> Result<CellRecord> {
    request.validate()?;
    ensure!(spec.workers > 0, "benchmark cell worker count must be nonzero");
    ensure!(
        spec.workers <= 16,
        "object cells support at most 16 workers (disjoint objects)"
    );
    ensure!(
        !(spec.gc && spec.workers > 1),
        "not admitted: a durable persistent GC call requires exactly one attached Store"
    );
    let read_ratio_percent = spec
        .read_ratio_percent
        .context("an object cell needs a read ratio")?;

    let directory = match spec.backend {
        BackendKind::OptanePmem => {
            let parent = std::env::var_os(PMEM_DIRECTORY_ENV)
                .with_context(|| format!("optane-pmem backend requires {PMEM_DIRECTORY_ENV}"))?;
            tempfile::Builder::new()
                .prefix("wasmtime-transaction-benchmark-objects-")
                .tempdir_in(parent)?
        }
        BackendKind::FileBacked => tempfile::Builder::new()
            .prefix("wasmtime-transaction-benchmark-objects-")
            .tempdir()?,
        BackendKind::Vmemory => {
            bail!("not admitted: object cells need checked persistent storage")
        }
    };
    let log_blocks = match std::env::var(PMEM_LOG_BLOCKS_ENV) {
        Ok(value) => value
            .parse::<u32>()
            .with_context(|| format!("{PMEM_LOG_BLOCKS_ENV} must be a block count"))?,
        Err(_) => DEFAULT_LOG_BLOCKS,
    };
    let memory_path = directory.path().join("memory");
    let log_path = directory.path().join("log");
    let mode = TransactionStorageMode::Create { log_blocks };
    let storage = match spec.backend {
        BackendKind::OptanePmem => TransactionStorageConfig::OptanePmem {
            memory_path,
            log_path,
            mode,
        },
        _ => TransactionStorageConfig::FileBacked {
            memory_path,
            log_path,
            mode,
        },
    };

    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, program())?;
    let mut components = TransactionComponentConfig::new(storage);
    components.automatic_gc = None;
    let mut owner = Store::new(&engine, ());
    owner.configure_transaction_components(&module, &components)?;
    owner.set_transaction_persistent_gc_schedule(None)?;
    let owner_instance = Instance::new(&mut owner, &module, &[])?;
    owner_instance
        .get_typed_func::<i32, ()>(&mut owner, "seed")?
        .call(&mut owner, initial_value(spec.workload))?;
    let ids: Vec<ObjectId> = owner
        .transaction_state()
        .persistent_root_ids()?
        .into_iter()
        .collect();
    ensure!(ids.len() == OBJECTS, "seeded {} roots", ids.len());
    let runtime = shared_runtime(&owner)?;
    // The driver runs as a test, but measures the runtime without the test
    // builds' rebuild-and-compare checks of skipped allocator refreshes.
    crate::runtime::vm::block_region::image_refresh_counter::measure_without_checks();

    let mut stores = Vec::with_capacity(spec.workers);
    for _ in 1..spec.workers {
        stores.push(ObjectWorkerStore::attach(&engine, &module, &owner)?);
    }
    // Worker 0 is the creating Store, so a one-worker cell has one attached
    // Store and may run persistent GC; it hands the Store back for the final
    // check.
    stores.insert(
        0,
        ObjectWorkerStore {
            store: owner,
            instance: owner_instance,
        },
    );
    let returned = Arc::new(Mutex::new(None::<ObjectWorkerStore>));

    let cell = Arc::new(ObjectCell {
        workload: spec.workload,
        read_ratio_percent,
        workers: spec.workers,
        ids,
    });
    let cancelled = Arc::new(AtomicBool::new(false));
    let phases = Arc::new(CellPhases::new(spec.workers, cancelled.clone()));
    let version_start = Arc::new(Mutex::new(None));
    let measured_gc = Arc::new(Mutex::new(GcMetrics::default()));
    #[cfg(test)]
    let gc_calls = Arc::new(AtomicU64::new(0));
    let warmup = Duration::from_millis(request.warmup_ms);
    let measurement = Duration::from_millis(request.measure_ms);
    let requested = warmup
        .checked_add(measurement)
        .context("benchmark requested duration overflow")?;
    // The same fixed watchdog as the linear-memory cells (`run_cell`).
    let grace = Duration::from_secs(5).max(requested.saturating_mul(2));
    #[cfg(test)]
    let grace = CELL_GRACE_FOR_TEST.with(|test| test.get()).unwrap_or(grace);
    let watchdog_duration = requested
        .checked_add(grace)
        .context("benchmark watchdog duration overflow")?;
    let cell_started = Instant::now();
    let watchdog_deadline =
        checked_deadline(cell_started, watchdog_duration, "benchmark cell watchdog")?;

    let mut jobs = Vec::with_capacity(spec.workers);
    for (index, mut worker) in stores.into_iter().enumerate() {
        let progress = Arc::new(AtomicU64::new(0));
        let progress_for_job = progress.clone();
        let cell = cell.clone();
        let cancelled = cancelled.clone();
        let phases = phases.clone();
        let version_start = version_start.clone();
        let measured_gc = measured_gc.clone();
        #[cfg(test)]
        let gc_calls = gc_calls.clone();
        let returned = returned.clone();
        let runtime = runtime.clone();
        let seed = spec.seed;
        let gc = spec.gc.then(|| GcCadence {
            interval: request.gc_commit_interval,
            since: 0,
            measured: GcMetrics::default(),
            #[cfg(test)]
            calls: 0,
        });
        jobs.push(WorkerJob::injected(
            format!("worker-{index}"),
            progress,
            move || {
                let _cleanup = clear_current_thread_transaction_on_drop_for_test();
                let mut worker_loop = WorkerLoop {
                    cell: &cell,
                    index,
                    rng: DeterministicRng::new(seed, index),
                    last_seen: vec![i32::MIN; OBJECTS],
                    cancelled: &cancelled,
                    progress: &progress_for_job,
                    gc,
                };
                let warmup_deadline = phases.begin_warmup(warmup, watchdog_deadline)?;
                let warm = worker_loop.run_until(&mut worker, warmup_deadline, false)?;
                let deadline = phases.begin_measurement(measurement, watchdog_deadline, || {
                    *version_start.lock().map_err(|_| {
                        crate::format_err!("benchmark version baseline lock is poisoned")
                    })? = Some(runtime_version_counter_snapshot(&runtime, 0)?);
                    Ok(())
                })?;
                let measured = worker_loop.run_until(&mut worker, deadline, true)?;
                if let Some(gc) = worker_loop.gc.take() {
                    #[cfg(test)]
                    gc_calls.fetch_add(gc.calls, Ordering::Relaxed);
                    *measured_gc
                        .lock()
                        .map_err(|_| crate::format_err!("benchmark GC metrics lock is poisoned"))? =
                        gc.measured;
                }
                ensure!(
                    worker.store.transaction_state().active_transaction().is_none(),
                    "worker {index} leaked an active transaction"
                );
                if index == 0 {
                    *returned
                        .lock()
                        .map_err(|_| crate::format_err!("benchmark Store slot is poisoned"))? =
                        Some(worker);
                }
                Ok(WorkerReport {
                    index,
                    metrics: measured.metrics,
                    write_commits: warm.write_commits + measured.write_commits,
                    ..WorkerReport::default()
                })
            },
        ));
    }

    let mut reports = supervise_jobs(
        spec,
        "warmup-and-measurement",
        jobs,
        watchdog_deadline,
        cancelled,
        &[phases.rendezvous()],
    )?;
    let effective_elapsed = phases.measurement_elapsed()?;
    reports.sort_by_key(|report| report.index);
    ensure!(
        reports
            .iter()
            .enumerate()
            .all(|(index, report)| report.index == index),
        "benchmark worker reports have missing or duplicate identities"
    );

    let mut owner = returned
        .lock()
        .map_err(|_| crate::format_err!("benchmark Store slot is poisoned"))?
        .take()
        .context("worker 0 did not return the creating Store")?;
    let final_values = read_all(&cell, &mut owner)
        .map_err(|error| cell_failure(spec, "final-check", format!("{error:#}")))?;
    let write_commits = reports
        .iter()
        .map(|report| report.write_commits)
        .collect::<Vec<_>>();
    #[cfg(test)]
    LAST_CELL_GC_TOTALS.with(|totals| {
        totals.set(Some(CellGcTotals {
            calls: gc_calls.load(Ordering::Relaxed),
            write_commits: write_commits.iter().sum(),
        }))
    });
    cell.check_final(&final_values, &write_commits)
        .map_err(|error| cell_failure(spec, "final-check", format!("{error:#}")))?;
    validate_runtime_lifecycle(&runtime)?;

    let version_start = version_start
        .lock()
        .map_err(|_| crate::format_err!("benchmark version baseline lock is poisoned"))?
        .context("benchmark version baseline was not captured")?;
    let version_end = runtime_version_counter_snapshot(&runtime, 0)?;
    let mut gc = measured_gc
        .lock()
        .map_err(|_| crate::format_err!("benchmark GC metrics lock is poisoned"))?
        .clone();
    gc.policy_mode = gc_policy_mode(&runtime)?.to_string();
    let worker_metrics = reports
        .iter()
        .map(|report| report.metrics.clone())
        .collect::<Vec<_>>();
    let conflicts = worker_metrics
        .iter()
        .map(|metrics| metrics.counts().conflict_aborts)
        .sum::<u64>();
    let metrics = CellMetrics::from_workers(
        &worker_metrics,
        CellAggregateInput {
            requested_elapsed: measurement,
            effective_elapsed,
            gc,
            versions: version_metrics_between(version_start, version_end, 0)?,
            in_place: Some(in_place_metrics_between(version_start, version_end)?),
            mvcc_gc: mvcc_gc_metrics_between(version_start, version_end)?,
            schedules: None,
            restore: None,
            // Disjoint writers that never read other workers' objects have
            // nothing to conflict on.
            anomalous_conflict: spec.workload == WorkloadKind::DisjointWrites
                && read_ratio_percent == 0
                && conflicts != 0,
        },
    )?;
    metrics.validate_finite()?;
    drop(owner);
    drop(directory);
    Ok(CellRecord {
        schema_version: SCHEMA_VERSION,
        spec: spec.clone(),
        metrics,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::transaction::benchmark::config::{DataKind, compiled_policy_name};

    fn request(workers: usize, gc: bool) -> BenchmarkRequest {
        let mut request = BenchmarkRequest::quick(compiled_policy_name().into());
        request.schema_version = 3;
        request.warmup_ms = 20;
        request.measure_ms = 100;
        request.backends = vec![BackendKind::FileBacked];
        request.workers = vec![workers];
        request.data_kinds = vec![DataKind::Object];
        request.read_ratios = vec![50];
        request.gc = gc;
        request.gc_commit_interval = 16;
        request.include_tfunc_control = false;
        request
    }

    /// Every object workload runs and passes its checks on file-backed
    /// storage, with several workers and, at one worker, with GC on.
    ///
    /// With GC on, the cell must call GC exactly once per
    /// `gc_commit_interval` write commits over the whole cell, and at least
    /// once. The check uses the whole-cell counts (`CellGcTotals`), not the
    /// measured barriers: one call takes 1.2 to 1.9 s in a debug build, far
    /// longer than the 100 ms window. A cell that wrote fewer than
    /// `gc_commit_interval` times (a loaded debug suite) cannot have called
    /// GC yet, so it runs again with twice the window until it has.
    ///
    /// The cell's watchdog is only a hang guard here: a cell overruns its
    /// phases by up to one GC call, which took over the timed cell's 5 s
    /// grace under a loaded debug suite (`cell watchdog timed out`), so the
    /// test grants the stall guard's bound instead.
    #[test]
    fn object_cells_run_and_check_their_invariants() -> Result<()> {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        CELL_GRACE_FOR_TEST.with(|grace| grace.set(Some(Duration::from_secs(300))));
        struct ResetGrace;
        impl Drop for ResetGrace {
            fn drop(&mut self) {
                CELL_GRACE_FOR_TEST.with(|grace| grace.set(None));
            }
        }
        let _reset = ResetGrace;
        for (workers, gc) in [(4, false), (1, true)] {
            let mut request = request(workers, gc);
            for entry in request.clone().cells(64) {
                if entry.spec.data_kind != DataKind::Object {
                    continue;
                }
                let mut attempts = 0;
                let (record, totals) = loop {
                    LAST_CELL_GC_TOTALS.with(|totals| totals.set(None));
                    let record = run_object_cell(&request, &entry.spec).with_context(|| {
                        format!("{:?} workers={workers} gc={gc}", entry.spec.workload)
                    })?;
                    let totals = LAST_CELL_GC_TOTALS
                        .with(|totals| totals.get())
                        .context("the object cell recorded no GC totals")?;
                    attempts += 1;
                    if !entry.spec.gc
                        || totals.write_commits >= request.gc_commit_interval
                        || attempts == 6
                    {
                        break (record, totals);
                    }
                    request.measure_ms *= 2;
                };
                assert!(record.metrics.counts.committed_operations > 0, "{:?}", entry.spec);
                assert_eq!(entry.spec.gc, gc, "{:?}", entry.spec);
                if gc {
                    assert!(
                        totals.write_commits >= request.gc_commit_interval,
                        "{:?}: {totals:?} after {attempts} runs, last window {} ms",
                        entry.spec,
                        request.measure_ms
                    );
                    assert_eq!(
                        totals.calls,
                        totals.write_commits / request.gc_commit_interval,
                        "{:?}: {totals:?}",
                        entry.spec
                    );
                    assert!(totals.calls > 0, "{:?}: {totals:?}", entry.spec);
                    assert!(record.metrics.gc.barriers <= totals.calls, "{:?}", entry.spec);
                } else {
                    assert_eq!(totals.calls, 0, "{:?}", entry.spec);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn a_torn_or_lost_state_fails_the_final_check() {
        let cell = |workload| ObjectCell {
            workload,
            read_ratio_percent: 0,
            workers: 2,
            ids: Vec::new(),
        };
        let mut values = vec![0; OBJECTS];
        values[HOT_OBJECT] = 3;
        let error = cell(WorkloadKind::HotKey)
            .check_final(&values, &[2, 2])
            .unwrap_err();
        assert!(format!("{error:#}").starts_with("invariant violated"), "{error:#}");
        let mut values = vec![1; OBJECTS];
        values[4] = 0;
        values[5] = 0;
        let error = cell(WorkloadKind::WriteSkew)
            .check_final(&values, &[])
            .unwrap_err();
        assert!(format!("{error:#}").starts_with("invariant violated"), "{error:#}");
        let values = vec![BANK_INITIAL_BALANCE; OBJECTS];
        cell(WorkloadKind::Bank).check_final(&values, &[]).unwrap();
    }
}
