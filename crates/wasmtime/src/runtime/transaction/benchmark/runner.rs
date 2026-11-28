use super::config::{BenchmarkRequest, CellSpec, DataKind, MAX_BENCHMARK_PHASE_MS, WorkloadKind};
use super::metrics::{
    CellAggregateInput, CellMetrics, CounterWindow, GcMetrics, InPlaceMetrics, VersionMetrics,
    WorkerMetrics,
};
use super::record::{CellRecord, FailureRecord, SCHEMA_VERSION};
use super::storage::{
    AttemptOutcome, BenchmarkStorage, GcBarrierObservation, VersionCounterSnapshot,
};
use super::workload::{
    DeterministicRng, MeasurementBaseline, OperationEffect, WorkerContext, WorkloadState,
    read_committed_u64s, write_skew_addresses,
};
use crate::prelude::*;
use crate::runtime::transaction::clear_current_thread_transaction_on_drop_for_test;
use std::any::Any;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, RwLock, RwLockReadGuard, TryLockError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(super) fn checked_deadline(start: Instant, duration: Duration, description: &str) -> Result<Instant> {
    start
        .checked_add(duration)
        .with_context(|| format!("{description} duration exceeds the supported Instant range"))
}

pub(super) struct WriteSkewPair {
    addresses: [u64; 2],
    rendezvous: Arc<CancellableRendezvous>,
}

struct RendezvousState {
    generation: u64,
    arrivals: usize,
    broken: bool,
}

pub(super) struct CancellableRendezvous {
    participants: usize,
    state: Mutex<RendezvousState>,
    changed: Condvar,
    cancelled: Arc<AtomicBool>,
}

impl CancellableRendezvous {
    pub(super) fn new(participants: usize, cancelled: Arc<AtomicBool>) -> Self {
        assert!(participants > 0);
        Self {
            participants,
            state: Mutex::new(RendezvousState {
                generation: 0,
                arrivals: 0,
                broken: false,
            }),
            changed: Condvar::new(),
            cancelled,
        }
    }

    pub(super) fn wait(&self, deadline: Instant) -> Result<()> {
        self.wait_for_leader(deadline).map(|_| ())
    }

    fn wait_for_leader(&self, deadline: Instant) -> Result<bool> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| crate::format_err!("benchmark rendezvous lock is poisoned"))?;
        if state.broken || self.cancelled.load(Ordering::Acquire) {
            bail!("benchmark rendezvous cancelled");
        }
        let generation = state.generation;
        state.arrivals += 1;
        if state.arrivals == self.participants {
            state.arrivals = 0;
            state.generation = state
                .generation
                .checked_add(1)
                .context("benchmark rendezvous generation overflow")?;
            self.changed.notify_all();
            return Ok(true);
        }

        loop {
            if state.broken || self.cancelled.load(Ordering::Acquire) {
                bail!("benchmark rendezvous cancelled");
            }
            if state.generation != generation {
                return Ok(false);
            }
            let now = Instant::now();
            if now >= deadline {
                state.broken = true;
                state.arrivals = 0;
                self.changed.notify_all();
                bail!("benchmark rendezvous timed out");
            }
            let remaining = deadline.saturating_duration_since(now);
            let (next, timeout) = self
                .changed
                .wait_timeout(state, remaining)
                .map_err(|_| crate::format_err!("benchmark rendezvous lock is poisoned"))?;
            state = next;
            if timeout.timed_out() && state.generation == generation {
                state.broken = true;
                state.arrivals = 0;
                self.changed.notify_all();
                bail!("benchmark rendezvous timed out");
            }
        }
    }

    pub(super) fn break_all(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.broken = true;
            state.arrivals = 0;
            self.changed.notify_all();
        }
    }
}

#[derive(Default)]
struct PhaseTimes {
    warmup_deadline: Option<Instant>,
    measurement_started: Option<Instant>,
    measurement_deadline: Option<Instant>,
}

pub(super) struct CellPhases {
    rendezvous: Arc<CancellableRendezvous>,
    times: Mutex<PhaseTimes>,
}

impl CellPhases {
    pub(super) fn new(participants: usize, cancelled: Arc<AtomicBool>) -> Self {
        Self {
            rendezvous: Arc::new(CancellableRendezvous::new(participants, cancelled)),
            times: Mutex::new(PhaseTimes::default()),
        }
    }

    pub(super) fn rendezvous(&self) -> Arc<CancellableRendezvous> {
        self.rendezvous.clone()
    }

    pub(super) fn begin_warmup(&self, duration: Duration, watchdog_deadline: Instant) -> Result<Instant> {
        let leader = self.rendezvous.wait_for_leader(watchdog_deadline)?;
        if leader {
            let warmup_deadline = checked_deadline(Instant::now(), duration, "benchmark warmup")?;
            self.times
                .lock()
                .map_err(|_| crate::format_err!("benchmark phase timing lock is poisoned"))?
                .warmup_deadline = Some(warmup_deadline);
        }
        self.rendezvous.wait(watchdog_deadline)?;
        self.times
            .lock()
            .map_err(|_| crate::format_err!("benchmark phase timing lock is poisoned"))?
            .warmup_deadline
            .context("benchmark warmup deadline was not initialized")
    }

    pub(super) fn begin_measurement(
        &self,
        duration: Duration,
        watchdog_deadline: Instant,
        prepare: impl FnOnce() -> Result<()>,
    ) -> Result<Instant> {
        let leader = self.rendezvous.wait_for_leader(watchdog_deadline)?;
        if leader {
            prepare()?;
            let started = Instant::now();
            let mut times = self
                .times
                .lock()
                .map_err(|_| crate::format_err!("benchmark phase timing lock is poisoned"))?;
            times.measurement_started = Some(started);
            times.measurement_deadline = Some(checked_deadline(
                started,
                duration,
                "benchmark measurement",
            )?);
        }
        self.rendezvous.wait(watchdog_deadline)?;
        self.times
            .lock()
            .map_err(|_| crate::format_err!("benchmark phase timing lock is poisoned"))?
            .measurement_deadline
            .context("benchmark measurement deadline was not initialized")
    }

    pub(super) fn measurement_elapsed(&self) -> Result<Duration> {
        Ok(self
            .times
            .lock()
            .map_err(|_| crate::format_err!("benchmark phase timing lock is poisoned"))?
            .measurement_started
            .context("benchmark measurement never started")?
            .elapsed())
    }
}

#[derive(Default)]
struct MaintenanceState {
    write_commits: u64,
    next_barrier: u64,
    gc: GcMetrics,
    barrier_pruned: u64,
}

pub(super) struct MaintenanceGate {
    attempts: RwLock<()>,
    maintenance: Mutex<MaintenanceState>,
    storage: Arc<BenchmarkStorage>,
    interval: u64,
    /// GC off (`BenchmarkRequest::gc`): no barrier inside the measurement
    /// window. The warmup and final barriers still run, outside it, so both
    /// passes start from the same pruned state and report residency alike.
    in_window: bool,
}

impl MaintenanceGate {
    fn new(storage: Arc<BenchmarkStorage>, interval: u64) -> Result<Self> {
        Self::with_window_gc(storage, interval, true)
    }

    fn with_window_gc(storage: Arc<BenchmarkStorage>, interval: u64, in_window: bool) -> Result<Self> {
        ensure!(interval > 0, "GC commit interval must be nonzero");
        Ok(Self {
            attempts: RwLock::new(()),
            maintenance: Mutex::new(MaintenanceState {
                next_barrier: interval,
                ..MaintenanceState::default()
            }),
            storage,
            interval,
            in_window,
        })
    }

    fn attempt_guard(&self) -> Result<RwLockReadGuard<'_, ()>> {
        self.attempts
            .read()
            .map_err(|_| crate::format_err!("benchmark maintenance gate is poisoned"))
    }

    pub(super) fn after_write_commit(&self) -> Result<()> {
        if !self.in_window {
            return Ok(());
        }
        let mut state = self
            .maintenance
            .lock()
            .map_err(|_| crate::format_err!("benchmark maintenance state is poisoned"))?;
        state.write_commits = state
            .write_commits
            .checked_add(1)
            .context("benchmark write-commit cadence overflow")?;
        if state.write_commits < state.next_barrier {
            return Ok(());
        }
        if !self.try_record_barrier(&mut state)? {
            return Ok(());
        }
        let crossed = state.write_commits / self.interval;
        state.next_barrier = crossed
            .checked_add(1)
            .and_then(|multiple| multiple.checked_mul(self.interval))
            .context("benchmark GC cadence overflow")?;
        Ok(())
    }

    fn warmup_barrier(&self) -> Result<()> {
        let mut state = self
            .maintenance
            .lock()
            .map_err(|_| crate::format_err!("benchmark maintenance state is poisoned"))?;
        let _exclusive = self
            .attempts
            .write()
            .map_err(|_| crate::format_err!("benchmark maintenance gate is poisoned"))?;
        self.storage.run_gc_barrier()?;
        *state = MaintenanceState {
            next_barrier: self.interval,
            ..MaintenanceState::default()
        };
        Ok(())
    }

    pub(super) fn final_barrier(&self) -> Result<()> {
        let mut state = self
            .maintenance
            .lock()
            .map_err(|_| crate::format_err!("benchmark maintenance state is poisoned"))?;
        self.record_barrier(&mut state)
    }

    fn record_barrier(&self, state: &mut MaintenanceState) -> Result<()> {
        let _exclusive = self
            .attempts
            .write()
            .map_err(|_| crate::format_err!("benchmark maintenance gate is poisoned"))?;
        let observation = self.storage.run_gc_barrier()?;
        merge_gc_observation(state, &observation)
    }

    fn try_record_barrier(&self, state: &mut MaintenanceState) -> Result<bool> {
        let _exclusive = match self.attempts.try_write() {
            Ok(exclusive) => exclusive,
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Poisoned(_)) => {
                bail!("benchmark maintenance gate is poisoned")
            }
        };
        let observation = self.storage.run_gc_barrier()?;
        merge_gc_observation(state, &observation)?;
        Ok(true)
    }

    fn metrics(&self) -> Result<(GcMetrics, u64)> {
        let state = self
            .maintenance
            .lock()
            .map_err(|_| crate::format_err!("benchmark maintenance state is poisoned"))?;
        Ok((state.gc.clone(), state.barrier_pruned))
    }
}

fn merge_gc_observation(
    state: &mut MaintenanceState,
    observation: &GcBarrierObservation,
) -> Result<()> {
    let elapsed_ns = u64::try_from(observation.elapsed.as_nanos()).unwrap_or(u64::MAX);
    state.gc.barriers = state
        .gc
        .barriers
        .checked_add(1)
        .context("benchmark GC barrier counter overflow")?;
    state.gc.total_ns = state
        .gc
        .total_ns
        .checked_add(elapsed_ns)
        .context("benchmark GC elapsed counter overflow")?;
    state.gc.max_pause_ns = state.gc.max_pause_ns.max(elapsed_ns);
    if state.gc.policy_mode.is_empty() {
        state.gc.policy_mode = observation.policy_mode.to_string();
    } else {
        ensure!(
            state.gc.policy_mode == observation.policy_mode,
            "benchmark GC policy mode changed from {} to {}",
            state.gc.policy_mode,
            observation.policy_mode
        );
    }
    state.barrier_pruned = state
        .barrier_pruned
        .checked_add(observation.barrier_removed_versions)
        .context("benchmark barrier-pruned version counter overflow")?;
    let _ = (
        observation.resident_versions_before,
        observation.resident_versions_after,
        observation.opportunistically_pruned_versions,
    );
    Ok(())
}

pub(super) fn retry_delay(rng: &mut DeterministicRng, consecutive_aborts: u32) -> Duration {
    let ceiling = 1u64 << consecutive_aborts.min(6);
    Duration::from_micros(1 + rng.next_u64() % ceiling.min(64))
}

pub(super) fn validate_write_skew_pair(left: u64, right: u64) -> Result<()> {
    ensure!(
        left <= 1 && right <= 1,
        "write-skew values must be zero or one"
    );
    ensure!(
        (left, right) != (0, 0),
        "write-skew invariant violated: observed (0,0)"
    );
    Ok(())
}

pub(super) fn run_write_skew_attempt(
    pair: &WriteSkewPair,
    worker: &mut WorkerContext,
) -> Result<AttemptOutcome<OperationEffect>> {
    let storage = worker.storage.clone();
    storage.begin(&mut worker.state)?;
    let result = (|| {
        let values = [
            storage.read_u64(&mut worker.state, pair.addresses[0])?,
            storage.read_u64(&mut worker.state, pair.addresses[1])?,
        ];
        if worker.write_skew_initial_attempt {
            worker.write_skew_initial_attempt = false;
            let deadline = worker
                .rendezvous_deadline
                .context("write-skew attempt has no rendezvous deadline")?;
            pair.rendezvous.wait(deadline)?;
        }
        let role = worker.write_skew_role;
        ensure!(role < 2, "write-skew role must be zero or one");
        let other = 1 - role;
        let writes = if values[other] == 1 {
            storage.stage_u64(&mut worker.state, pair.addresses[role], 0)?;
            1
        } else {
            0
        };
        Ok(OperationEffect {
            checksum: values[0].wrapping_add(values[1]),
            writes,
            counter_delta: 0,
        })
    })();
    storage.finish_attempt(&mut worker.state, result)
}

fn run_restore_attempt(
    pair: &WriteSkewPair,
    worker: &mut WorkerContext,
) -> Result<AttemptOutcome<OperationEffect>> {
    let storage = worker.storage.clone();
    storage.begin(&mut worker.state)?;
    let result = (|| {
        storage.stage_u64(&mut worker.state, pair.addresses[0], 1)?;
        storage.stage_u64(&mut worker.state, pair.addresses[1], 1)?;
        Ok(OperationEffect {
            checksum: 0,
            writes: 2,
            counter_delta: 0,
        })
    })();
    storage.finish_attempt(&mut worker.state, result)
}

fn retry_logical_operation(
    worker: &mut WorkerContext,
    metrics: &mut WorkerMetrics,
    maintenance: &MaintenanceGate,
    cancelled: &AtomicBool,
    mut attempt: impl FnMut(&mut WorkerContext) -> Result<AttemptOutcome<OperationEffect>>,
) -> Result<OperationEffect> {
    let logical_started = Instant::now();
    let mut consecutive_aborts = 0u32;
    loop {
        ensure!(
            !cancelled.load(Ordering::Acquire),
            "benchmark cell cancelled during logical operation"
        );
        let outcome = {
            let _attempt_guard = maintenance.attempt_guard()?;
            attempt(worker)?
        };
        match outcome {
            AttemptOutcome::Committed(effect) => {
                metrics.record_commit(logical_started.elapsed())?;
                consecutive_aborts = 0;
                if effect.writes != 0 {
                    maintenance.after_write_commit()?;
                }
                let _ = consecutive_aborts;
                return Ok(effect);
            }
            AttemptOutcome::Conflict => {
                metrics.record_conflict()?;
                let delay = retry_delay(&mut worker.rng, consecutive_aborts);
                consecutive_aborts = consecutive_aborts.saturating_add(1);
                ensure!(
                    !cancelled.load(Ordering::Acquire),
                    "benchmark cell cancelled before retry"
                );
                thread::sleep(delay);
            }
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct WorkerReport {
    pub(super) index: usize,
    pub(super) metrics: WorkerMetrics,
    /// Object cells: write commits over warmup and measurement, for the
    /// final-state check.
    pub(super) write_commits: u64,
    pub(super) restore: WorkerMetrics,
    pub(super) schedules: u64,
    pub(super) observed_pairs: Vec<[u64; 2]>,
    pub(super) final_pairs: Vec<[u64; 2]>,
}

type WorkerFn = Box<dyn FnOnce() -> Result<WorkerReport> + Send + 'static>;
type WorkerThreadFn = Box<dyn FnOnce() + Send + 'static>;

trait WorkerSpawner {
    fn spawn(&mut self, name: String, run: WorkerThreadFn) -> std::io::Result<JoinHandle<()>>;
}

struct SystemWorkerSpawner;

impl WorkerSpawner for SystemWorkerSpawner {
    fn spawn(&mut self, name: String, run: WorkerThreadFn) -> std::io::Result<JoinHandle<()>> {
        thread::Builder::new().name(name).spawn(run)
    }
}

pub(super) struct WorkerJob {
    name: String,
    progress: Arc<AtomicU64>,
    run: WorkerFn,
}

impl WorkerJob {
    pub(super) fn injected(
        name: impl Into<String>,
        progress: Arc<AtomicU64>,
        run: impl FnOnce() -> Result<WorkerReport> + Send + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            progress,
            run: Box::new(run),
        }
    }
}

enum WorkerOutcome {
    Completed(WorkerReport),
    Failed(String),
    Panicked(String),
}

struct WorkerEvent {
    name: String,
    outcome: WorkerOutcome,
}

pub(super) struct RunningWorker {
    name: String,
    progress: Arc<AtomicU64>,
    handle: Option<JoinHandle<()>>,
}

struct SpawnJobsFailure {
    message: String,
    running: Vec<RunningWorker>,
}

fn spawn_jobs_with(
    jobs: Vec<WorkerJob>,
    spawner: &mut impl WorkerSpawner,
) -> std::result::Result<(Vec<RunningWorker>, Receiver<WorkerEvent>), SpawnJobsFailure> {
    let (sender, receiver) = mpsc::channel();
    let mut running = Vec::with_capacity(jobs.len());
    for job in jobs {
        let name = job.name;
        let thread_name = name.clone();
        let event_name = name.clone();
        let progress = job.progress;
        let progress_for_handle = progress.clone();
        let sender = sender.clone();
        let run = job.run;
        let handle = match spawner.spawn(
            thread_name,
            Box::new(move || {
                let outcome = match catch_unwind(AssertUnwindSafe(run)) {
                    Ok(Ok(report)) => WorkerOutcome::Completed(report),
                    Ok(Err(error)) => WorkerOutcome::Failed(format!("{error:#}")),
                    Err(payload) => WorkerOutcome::Panicked(panic_payload(payload)),
                };
                let _ = sender.send(WorkerEvent {
                    name: event_name,
                    outcome,
                });
            }),
        ) {
            Ok(handle) => handle,
            Err(error) => {
                return Err(SpawnJobsFailure {
                    message: format!("failed to spawn benchmark worker {name}: {error}"),
                    running,
                });
            }
        };
        running.push(RunningWorker {
            name,
            progress: progress_for_handle,
            handle: Some(handle),
        });
    }
    drop(sender);
    Ok((running, receiver))
}

fn panic_payload(payload: Box<dyn Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

/// When a supervisor gives up on its workers.
///
/// A timed benchmark cell (`run_cell`, which the CC benchmark tool drives)
/// uses a fixed deadline, an `Instant`: its phases have a known length, so a
/// cell that overruns them by the grace is broken. A fixed-schedule test cell
/// has no timed phase. Its schedule count bounds its work, and a loaded host
/// slows each step but adds none, so it uses [`StallWatchdog`], which fails
/// only when no worker makes progress for a while.
pub(super) trait CellWatchdog {
    /// When the supervisor next wakes to look at the workers, given their
    /// progress counters at `now`, or `None` if it gives up now.
    fn next_check(&mut self, running: &[RunningWorker], now: Instant) -> Option<Instant>;

    /// Whether a wait that timed out at the instant `next_check` returned
    /// means the supervisor gives up.
    fn expired_on_timeout(&mut self, running: &[RunningWorker]) -> bool;

    /// How long the supervisor waits for cancelled or finishing workers to
    /// terminate.
    fn drain_deadline(&self) -> Instant;

    /// The primary failure reported when the supervisor gives up.
    fn expired_message(&self) -> String;
}

/// A fixed deadline: the supervisor sleeps until it and gives up there.
impl CellWatchdog for Instant {
    fn next_check(&mut self, _running: &[RunningWorker], now: Instant) -> Option<Instant> {
        (now < *self).then_some(*self)
    }

    fn expired_on_timeout(&mut self, _running: &[RunningWorker]) -> bool {
        true
    }

    fn drain_deadline(&self) -> Instant {
        *self
    }

    fn expired_message(&self) -> String {
        "cell watchdog timed out".to_string()
    }
}

/// Longest time a fixed-schedule test cell may go without any worker
/// completing a logical operation. A hang guard only, the same bound as the
/// collector tests' stall guard: 16 file-backed workers take about 2 s alone
/// and took over 150 s in total under the full parallel suite, so one
/// operation of theirs takes far less than this even on a loaded host.
const FIXED_CELL_STALL_TIMEOUT: Duration = Duration::from_secs(300);

/// A watchdog that fails only on a stall: when the sum of the workers'
/// progress counters (completed logical operations) has not changed for
/// `stall_timeout`. Aborted attempts deliberately do not count: a retry loop
/// that only aborts is a livelock, and the retry loop has no bound of its
/// own, so counting aborts would let a livelocked cell run forever.
///
/// Progress is only seen when the supervisor wakes, and a worker wakes it
/// only when it finishes, so the watchdog also wakes it every
/// `1/STALL_POLLS_PER_WINDOW` of the window. A stall is then detected at most
/// that much later than one window after the last progress, instead of up to
/// two windows after it when progress was last sampled at a deadline.
struct StallWatchdog {
    stall_timeout: Duration,
    observed: u64,
    last_progress: Instant,
}

const STALL_POLLS_PER_WINDOW: u32 = 16;

impl StallWatchdog {
    fn new(stall_timeout: Duration) -> Self {
        Self {
            stall_timeout,
            observed: 0,
            last_progress: Instant::now(),
        }
    }

    /// The instant one window after the last progress seen, after looking
    /// at the workers' counters again.
    fn observe(&mut self, running: &[RunningWorker]) -> Instant {
        let total = running
            .iter()
            .map(|worker| worker.progress.load(Ordering::Acquire))
            .fold(0u64, u64::wrapping_add);
        if total != self.observed {
            self.observed = total;
            self.last_progress = Instant::now();
        }
        self.last_progress + self.stall_timeout
    }
}

impl CellWatchdog for StallWatchdog {
    fn next_check(&mut self, running: &[RunningWorker], now: Instant) -> Option<Instant> {
        let stalled_at = self.observe(running);
        (now < stalled_at)
            .then(|| stalled_at.min(now + self.stall_timeout / STALL_POLLS_PER_WINDOW))
    }

    fn expired_on_timeout(&mut self, running: &[RunningWorker]) -> bool {
        Instant::now() >= self.observe(running)
    }

    fn drain_deadline(&self) -> Instant {
        self.last_progress + self.stall_timeout
    }

    fn expired_message(&self) -> String {
        format!(
            "cell watchdog: no worker progress for {:?}",
            self.stall_timeout
        )
    }
}

pub(super) fn supervise_jobs(
    spec: &CellSpec,
    phase: &str,
    jobs: Vec<WorkerJob>,
    watchdog: impl CellWatchdog,
    cancelled: Arc<AtomicBool>,
    rendezvous: &[Arc<CancellableRendezvous>],
) -> Result<Vec<WorkerReport>> {
    supervise_jobs_with_spawner(
        spec,
        phase,
        jobs,
        watchdog,
        cancelled,
        rendezvous,
        &mut SystemWorkerSpawner,
    )
}

fn supervise_jobs_with_spawner(
    spec: &CellSpec,
    phase: &str,
    jobs: Vec<WorkerJob>,
    mut watchdog: impl CellWatchdog,
    cancelled: Arc<AtomicBool>,
    rendezvous: &[Arc<CancellableRendezvous>],
    spawner: &mut impl WorkerSpawner,
) -> Result<Vec<WorkerReport>> {
    let (mut running, receiver) = match spawn_jobs_with(jobs, spawner) {
        Ok(spawned) => spawned,
        Err(failure) => {
            let mut running = failure.running;
            cancel_workers(&cancelled, rendezvous);
            drain_finished_workers(&mut running, watchdog.drain_deadline());
            return Err(cell_failure(
                spec,
                "worker-startup",
                format!(
                    "{} while preparing {phase}; unfinished workers: {}; last progress: {}",
                    failure.message,
                    unfinished_workers(&running),
                    worker_progress(&running)
                ),
            ));
        }
    };
    let expected = running.len();
    let mut reports = Vec::with_capacity(expected);
    let mut primary_failure = None;

    while reports.len() < expected && primary_failure.is_none() {
        let now = Instant::now();
        let Some(next_check) = watchdog.next_check(&running, now) else {
            primary_failure = Some(watchdog.expired_message());
            break;
        };
        match receiver.recv_timeout(next_check.saturating_duration_since(now)) {
            Ok(event) => match event.outcome {
                WorkerOutcome::Completed(report) => reports.push(report),
                WorkerOutcome::Failed(message) => {
                    primary_failure = Some(format!("worker {} failed: {message}", event.name));
                }
                WorkerOutcome::Panicked(message) => {
                    primary_failure = Some(format!("worker {} panicked: {message}", event.name));
                }
            },
            // A fixed deadline fails as soon as its wait times out. A stall
            // watchdog woke only to sample progress, or its window moved on
            // because a worker made progress during the wait.
            Err(RecvTimeoutError::Timeout) => {
                if watchdog.expired_on_timeout(&running) {
                    primary_failure = Some(watchdog.expired_message());
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                primary_failure = Some("worker supervisor channel disconnected".to_string());
            }
        }
    }

    if let Some(failure) = primary_failure {
        cancel_workers(&cancelled, rendezvous);
        drain_finished_workers(&mut running, watchdog.drain_deadline());
        let progress = worker_progress(&running);
        let unfinished = unfinished_workers(&running);
        return Err(cell_failure(
            spec,
            phase,
            format!("{failure}; unfinished workers: {unfinished}; last progress: {progress}"),
        ));
    }

    drain_finished_workers(&mut running, watchdog.drain_deadline());
    let unfinished = unfinished_workers(&running);
    if unfinished != "none" {
        cancel_workers(&cancelled, rendezvous);
        return Err(cell_failure(
            spec,
            phase,
            format!(
                "workers reported completion but did not terminate: {unfinished}; last progress: {}",
                worker_progress(&running)
            ),
        ));
    }
    Ok(reports)
}

fn cancel_workers(cancelled: &AtomicBool, rendezvous: &[Arc<CancellableRendezvous>]) {
    cancelled.store(true, Ordering::Release);
    for rendezvous in rendezvous {
        rendezvous.break_all();
    }
}

fn drain_finished_workers(running: &mut [RunningWorker], deadline: Instant) {
    loop {
        for worker in running.iter_mut() {
            let finished = worker.handle.as_ref().is_some_and(JoinHandle::is_finished);
            if finished {
                if let Some(handle) = worker.handle.take() {
                    let _ = handle.join();
                }
            }
        }
        if running.iter().all(|worker| worker.handle.is_none()) || Instant::now() >= deadline {
            return;
        }
        thread::yield_now();
    }
}

fn worker_progress(running: &[RunningWorker]) -> String {
    running
        .iter()
        .map(|worker| {
            format!(
                "{}={}",
                worker.name,
                worker.progress.load(Ordering::Acquire)
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn unfinished_workers(running: &[RunningWorker]) -> String {
    let unfinished = running
        .iter()
        .filter(|worker| worker.handle.is_some())
        .map(|worker| worker.name.clone())
        .collect::<Vec<_>>();
    if unfinished.is_empty() {
        "none".to_string()
    } else {
        unfinished.join(", ")
    }
}

#[derive(Debug)]
struct CellRunFailure {
    record: FailureRecord,
}

impl fmt::Display for CellRunFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cell = self
            .record
            .cell
            .as_ref()
            .map(cell_name)
            .unwrap_or_else(|| "unknown".into());
        write!(
            formatter,
            "transaction benchmark failure in cell {} during phase {}: {}",
            cell, self.record.phase, self.record.message
        )
    }
}

impl std::error::Error for CellRunFailure {}

pub(super) fn cell_failure_record(error: &crate::Error) -> Option<&FailureRecord> {
    error
        .downcast_ref::<CellRunFailure>()
        .map(|failure| &failure.record)
}

pub(super) fn cell_failure(spec: &CellSpec, phase: &str, message: String) -> crate::Error {
    let failure = FailureRecord {
        schema_version: SCHEMA_VERSION,
        policy: spec.policy.clone(),
        cell: Some(spec.clone()),
        phase: phase.to_string(),
        message,
    };
    crate::Error::new(CellRunFailure { record: failure })
}

fn cell_name(spec: &CellSpec) -> String {
    format!(
        "{}/{}/{}/{}-workers/repetition-{}",
        spec.policy,
        spec.backend.name(),
        match spec.workload {
            WorkloadKind::ReadOnly => "read-only",
            WorkloadKind::DisjointWrites => "disjoint-writes",
            WorkloadKind::HotKey => "hot-key",
            WorkloadKind::Bank => "bank",
            WorkloadKind::WriteSkew => "write-skew",
        },
        spec.workers,
        spec.repetition
    )
}

fn supervise_test_jobs(
    spec: &CellSpec,
    phase: &str,
    jobs: Vec<WorkerJob>,
    requested: Duration,
    grace: Duration,
    cancelled: Arc<AtomicBool>,
    rendezvous: Vec<Arc<CancellableRendezvous>>,
) -> Result<Vec<WorkerReport>> {
    let watchdog_duration = requested
        .checked_add(grace)
        .context("benchmark test watchdog duration overflow")?;
    supervise_jobs(
        spec,
        phase,
        jobs,
        checked_deadline(Instant::now(), watchdog_duration, "benchmark test watchdog")?,
        cancelled,
        &rendezvous,
    )
}

enum PhaseLimit {
    Deadline(Instant),
    Schedules(u64),
}

fn run_standard_phase(
    workload: &WorkloadState,
    worker: &mut WorkerContext,
    maintenance: &MaintenanceGate,
    cancelled: &AtomicBool,
    progress: &AtomicU64,
    deadline: Instant,
) -> Result<WorkerReport> {
    let mut report = WorkerReport::default();
    while Instant::now() < deadline && !cancelled.load(Ordering::Acquire) {
        let sequence = worker.sequence;
        retry_logical_operation(
            worker,
            &mut report.metrics,
            maintenance,
            cancelled,
            |worker| workload.execute_attempt(worker, sequence),
        )?;
        worker.sequence = worker
            .sequence
            .checked_add(1)
            .context("benchmark logical-operation sequence overflow")?;
        progress.fetch_add(1, Ordering::Release);
    }
    Ok(report)
}

fn run_write_skew_phase(
    pair: &WriteSkewPair,
    worker: &mut WorkerContext,
    maintenance: &MaintenanceGate,
    cancelled: &AtomicBool,
    progress: &AtomicU64,
    limit: PhaseLimit,
    continue_schedule: &AtomicBool,
    rendezvous_deadline: Instant,
) -> Result<WorkerReport> {
    let mut report = WorkerReport::default();
    let role = worker.write_skew_role;
    let mut completed = 0u64;
    loop {
        ensure!(
            !cancelled.load(Ordering::Acquire),
            "benchmark cell cancelled before write-skew schedule"
        );
        worker.begin_write_skew_operation(role, rendezvous_deadline);
        retry_logical_operation(
            worker,
            &mut report.metrics,
            maintenance,
            cancelled,
            |worker| run_write_skew_attempt(pair, worker),
        )?;
        worker.sequence = worker
            .sequence
            .checked_add(1)
            .context("benchmark logical-operation sequence overflow")?;
        progress.fetch_add(1, Ordering::Release);

        pair.rendezvous.wait(rendezvous_deadline)?;
        if role == 0 {
            let observed = read_pair_with_gate(pair, worker, maintenance)?;
            validate_write_skew_pair(observed[0], observed[1])?;
            report.observed_pairs.push(observed);
            report.schedules = report
                .schedules
                .checked_add(1)
                .context("write-skew schedule counter overflow")?;
            completed = completed
                .checked_add(1)
                .context("write-skew schedule counter overflow")?;
            retry_logical_operation(
                worker,
                &mut report.restore,
                maintenance,
                cancelled,
                |worker| run_restore_attempt(pair, worker),
            )?;
            let restored = read_pair_with_gate(pair, worker, maintenance)?;
            ensure!(
                restored == [1, 1],
                "write-skew restore produced ({},{})",
                restored[0],
                restored[1]
            );
            report.final_pairs.push(restored);
            let keep_running = match limit {
                PhaseLimit::Deadline(deadline) => Instant::now() < deadline,
                PhaseLimit::Schedules(schedules) => completed < schedules,
            };
            continue_schedule.store(keep_running, Ordering::Release);
        }
        pair.rendezvous.wait(rendezvous_deadline)?;
        if !continue_schedule.load(Ordering::Acquire) {
            break;
        }
    }
    Ok(report)
}

fn run_write_skew_control_phase(
    pair: &WriteSkewPair,
    worker: &mut WorkerContext,
    maintenance: &MaintenanceGate,
    cancelled: &AtomicBool,
    progress: &AtomicU64,
    limit: PhaseLimit,
    rendezvous_deadline: Instant,
) -> Result<WorkerReport> {
    let mut report = WorkerReport::default();
    loop {
        if matches!(limit, PhaseLimit::Deadline(deadline) if Instant::now() >= deadline) {
            break;
        }
        for role in 0..2 {
            worker.begin_write_skew_operation(role, rendezvous_deadline);
            retry_logical_operation(
                worker,
                &mut report.metrics,
                maintenance,
                cancelled,
                |worker| run_write_skew_attempt(pair, worker),
            )?;
            worker.sequence = worker
                .sequence
                .checked_add(1)
                .context("benchmark logical-operation sequence overflow")?;
            progress.fetch_add(1, Ordering::Release);
        }
        let observed = read_pair_with_gate(pair, worker, maintenance)?;
        validate_write_skew_pair(observed[0], observed[1])?;
        report.observed_pairs.push(observed);
        report.schedules = report
            .schedules
            .checked_add(1)
            .context("write-skew schedule counter overflow")?;
        retry_logical_operation(
            worker,
            &mut report.restore,
            maintenance,
            cancelled,
            |worker| run_restore_attempt(pair, worker),
        )?;
        let restored = read_pair_with_gate(pair, worker, maintenance)?;
        ensure!(
            restored == [1, 1],
            "write-skew restore did not restore (1,1)"
        );
        report.final_pairs.push(restored);
        if matches!(limit, PhaseLimit::Schedules(schedules) if report.schedules >= schedules) {
            break;
        }
    }
    Ok(report)
}

fn read_pair_with_gate(
    pair: &WriteSkewPair,
    worker: &mut WorkerContext,
    maintenance: &MaintenanceGate,
) -> Result<[u64; 2]> {
    let _attempt_guard = maintenance.attempt_guard()?;
    // Other pairs can still publish under this shared gate. Cold-opening a
    // file-backed log would require the entire cohort to be idle, so use the
    // worker's already-open log with a fresh ordinary read transaction.
    read_committed_u64s(&worker.storage, &mut worker.state, pair.addresses)
}

fn merge_report(target: &mut WorkerReport, source: WorkerReport) -> Result<()> {
    target.metrics.merge(&source.metrics)?;
    target.restore.merge(&source.restore)?;
    target.schedules = target
        .schedules
        .checked_add(source.schedules)
        .context("write-skew schedule counter overflow")?;
    target.observed_pairs.extend(source.observed_pairs);
    target.final_pairs.extend(source.final_pairs);
    Ok(())
}

fn make_write_skew_pairs(
    workers: usize,
    cancelled: &Arc<AtomicBool>,
) -> Result<Vec<Arc<WriteSkewPair>>> {
    let pair_count = if workers == 1 { 1 } else { workers.div_ceil(2) };
    ensure!(
        workers == 1 || workers % 2 == 0,
        "parallel write-skew cells require an even worker count"
    );
    (0..pair_count)
        .map(|pair| {
            let participants = if workers == 1 { 1 } else { 2 };
            Ok(Arc::new(WriteSkewPair {
                addresses: write_skew_addresses(pair)?,
                rendezvous: Arc::new(CancellableRendezvous::new(participants, cancelled.clone())),
            }))
        })
        .collect()
}

fn rendezvous_list(
    pairs: &[Arc<WriteSkewPair>],
    phase: Option<Arc<CancellableRendezvous>>,
) -> Vec<Arc<CancellableRendezvous>> {
    let mut rendezvous = pairs
        .iter()
        .map(|pair| pair.rendezvous.clone())
        .collect::<Vec<_>>();
    rendezvous.extend(phase);
    rendezvous
}

pub(super) fn run_cell(request: &BenchmarkRequest, spec: &CellSpec) -> Result<CellRecord> {
    request.validate()?;
    ensure!(
        request.warmup_ms <= MAX_BENCHMARK_PHASE_MS && request.measure_ms <= MAX_BENCHMARK_PHASE_MS,
        "benchmark warmup and measurement duration must each be at most {MAX_BENCHMARK_PHASE_MS} milliseconds"
    );
    ensure!(
        spec.workers > 0,
        "benchmark cell worker count must be nonzero"
    );
    if spec.data_kind == DataKind::Object {
        return super::object::run_object_cell(request, spec);
    }
    let storage = BenchmarkStorage::new(spec.backend)?;
    let workload = Arc::new(WorkloadState::initialize(&storage, spec)?);
    let maintenance = Arc::new(MaintenanceGate::with_window_gc(
        storage.clone(),
        request.gc_commit_interval,
        spec.gc,
    )?);
    let cancelled = Arc::new(AtomicBool::new(false));
    let pairs = if spec.workload == WorkloadKind::WriteSkew {
        make_write_skew_pairs(spec.workers, &cancelled)?
    } else {
        Vec::new()
    };
    let pair_continuations = (0..pairs.len())
        .map(|_| Arc::new(AtomicBool::new(true)))
        .collect::<Vec<_>>();
    let phases = Arc::new(CellPhases::new(spec.workers, cancelled.clone()));
    let baseline = Arc::new(Mutex::new(None));
    let version_start = Arc::new(Mutex::new(None));
    let cell_started = Instant::now();
    let warmup = Duration::from_millis(request.warmup_ms);
    let measurement = Duration::from_millis(request.measure_ms);
    let requested = warmup
        .checked_add(measurement)
        .context("benchmark requested duration overflow")?;
    let grace = Duration::from_secs(5).max(requested.saturating_mul(2));
    let watchdog_duration = requested
        .checked_add(grace)
        .context("benchmark watchdog duration overflow")?;
    let watchdog_deadline =
        checked_deadline(cell_started, watchdog_duration, "benchmark cell watchdog")?;
    let mut jobs = Vec::with_capacity(spec.workers);
    let worker_count = spec.workers;

    for index in 0..spec.workers {
        let name = format!("worker-{index}");
        let progress = Arc::new(AtomicU64::new(0));
        let progress_for_job = progress.clone();
        let storage = storage.clone();
        let workload = workload.clone();
        let maintenance = maintenance.clone();
        let cancelled_for_job = cancelled.clone();
        let phases = phases.clone();
        let baseline = baseline.clone();
        let version_start = version_start.clone();
        let pair = pairs.get(index / 2).cloned();
        let pair_continue = pair_continuations.get(index / 2).cloned();
        let seed = spec.seed;
        let workload_kind = spec.workload;
        jobs.push(WorkerJob::injected(name, progress, move || {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let mut worker = WorkerContext::new(&storage, seed, index)?;
            let warmup_deadline = phases.begin_warmup(warmup, watchdog_deadline)?;
            let warmup_report = match workload_kind {
                WorkloadKind::WriteSkew if worker_count == 1 => run_write_skew_control_phase(
                    pair.as_ref().unwrap(),
                    &mut worker,
                    &maintenance,
                    &cancelled_for_job,
                    &progress_for_job,
                    PhaseLimit::Deadline(warmup_deadline),
                    watchdog_deadline,
                )?,
                WorkloadKind::WriteSkew => run_write_skew_phase(
                    pair.as_ref().unwrap(),
                    &mut worker,
                    &maintenance,
                    &cancelled_for_job,
                    &progress_for_job,
                    PhaseLimit::Deadline(warmup_deadline),
                    pair_continue.as_ref().unwrap(),
                    watchdog_deadline,
                )?,
                _ => run_standard_phase(
                    &workload,
                    &mut worker,
                    &maintenance,
                    &cancelled_for_job,
                    &progress_for_job,
                    warmup_deadline,
                )?,
            };
            drop(warmup_report);
            let deadline = phases.begin_measurement(measurement, watchdog_deadline, || {
                maintenance.warmup_barrier()?;
                let _attempt_guard = maintenance.attempt_guard()?;
                *baseline
                    .lock()
                    .map_err(|_| crate::format_err!("benchmark baseline lock is poisoned"))? =
                    Some(workload.capture_baseline(&storage)?);
                *version_start.lock().map_err(|_| {
                    crate::format_err!("benchmark version baseline lock is poisoned")
                })? = Some(storage.version_counter_snapshot()?);
                Ok(())
            })?;
            let mut report = match workload_kind {
                WorkloadKind::WriteSkew if worker_count == 1 => run_write_skew_control_phase(
                    pair.as_ref().unwrap(),
                    &mut worker,
                    &maintenance,
                    &cancelled_for_job,
                    &progress_for_job,
                    PhaseLimit::Deadline(deadline),
                    watchdog_deadline,
                )?,
                WorkloadKind::WriteSkew => run_write_skew_phase(
                    pair.as_ref().unwrap(),
                    &mut worker,
                    &maintenance,
                    &cancelled_for_job,
                    &progress_for_job,
                    PhaseLimit::Deadline(deadline),
                    pair_continue.as_ref().unwrap(),
                    watchdog_deadline,
                )?,
                _ => run_standard_phase(
                    &workload,
                    &mut worker,
                    &maintenance,
                    &cancelled_for_job,
                    &progress_for_job,
                    deadline,
                )?,
            };
            report.index = index;
            ensure!(
                worker.state.active_transaction().is_none(),
                "worker {index} leaked an active transaction"
            );
            Ok(report)
        }));
    }

    let reports = supervise_jobs(
        spec,
        "warmup-and-measurement",
        jobs,
        watchdog_deadline,
        cancelled,
        &rendezvous_list(&pairs, Some(phases.rendezvous())),
    )?;
    maintenance.final_barrier()?;
    let effective_elapsed = phases.measurement_elapsed()?;
    let baseline = baseline
        .lock()
        .map_err(|_| crate::format_err!("benchmark baseline lock is poisoned"))?
        .clone()
        .context("benchmark baseline was not captured")?;
    let version_start = version_start
        .lock()
        .map_err(|_| crate::format_err!("benchmark version baseline lock is poisoned"))?
        .context("benchmark version baseline was not captured")?;
    finish_cell(
        spec,
        &storage,
        &workload,
        &maintenance,
        &baseline,
        version_start,
        reports,
        measurement,
        effective_elapsed,
    )
    .map(|outcome| outcome.record)
}

struct FixedWriteSkewOutcome {
    record: CellRecord,
    schedules: u64,
    observed_pairs: Vec<[u64; 2]>,
    final_pairs: Vec<[u64; 2]>,
}

/// How far ahead the rendezvous waits of a fixed-schedule cell's workers are
/// bounded. Not a hang guard: when the supervisor's [`StallWatchdog`] gives up
/// it breaks every rendezvous of the cell, which wakes these waits. The bound
/// only has to lie beyond any stall window, so that a slow but progressing
/// cell never fails on it.
const FIXED_CELL_RENDEZVOUS_BACKSTOP: Duration = Duration::from_secs(24 * 60 * 60);

fn run_fixed_write_skew_cell(
    request: &BenchmarkRequest,
    spec: &CellSpec,
    schedules: u64,
) -> Result<FixedWriteSkewOutcome> {
    run_fixed_write_skew_cell_with(request, spec, schedules, FIXED_CELL_STALL_TIMEOUT, |_| {})
}

/// [`run_fixed_write_skew_cell`] with its stall window chosen by the caller,
/// and `before_workers` called with the cell's maintenance gate just before
/// its workers start: a test seam that lets a test stall the cell.
fn run_fixed_write_skew_cell_with(
    request: &BenchmarkRequest,
    spec: &CellSpec,
    schedules: u64,
    stall_timeout: Duration,
    before_workers: impl FnOnce(&Arc<MaintenanceGate>),
) -> Result<FixedWriteSkewOutcome> {
    ensure!(spec.workload == WorkloadKind::WriteSkew);
    ensure!(
        schedules > 0,
        "fixed write-skew schedule count must be nonzero"
    );
    let storage = BenchmarkStorage::new(spec.backend)?;
    let workload = WorkloadState::initialize(&storage, spec)?;
    let maintenance = Arc::new(MaintenanceGate::new(
        storage.clone(),
        request.gc_commit_interval,
    )?);
    maintenance.warmup_barrier()?;
    let (baseline, version_start) = {
        let _attempt_guard = maintenance.attempt_guard()?;
        (
            workload.capture_baseline(&storage)?,
            storage.version_counter_snapshot()?,
        )
    };
    let cancelled = Arc::new(AtomicBool::new(false));
    let pairs = make_write_skew_pairs(spec.workers, &cancelled)?;
    let continuations = (0..pairs.len())
        .map(|_| Arc::new(AtomicBool::new(true)))
        .collect::<Vec<_>>();
    let start = Arc::new(CancellableRendezvous::new(spec.workers, cancelled.clone()));
    let measurement_started = Arc::new(Mutex::new(None));
    // The schedule count bounds the work; only a stall fails the cell. A
    // bound on the whole run would fail a correct cell on a loaded host:
    // every commit pays region-wide allocator work (about 2 ms per commit for
    // a 4096-block log), and under the full parallel test suite 16 workers
    // took over 150 seconds.
    let rendezvous_deadline = checked_deadline(
        Instant::now(),
        FIXED_CELL_RENDEZVOUS_BACKSTOP,
        "fixed write-skew rendezvous backstop",
    )?;
    let mut jobs = Vec::new();
    for index in 0..spec.workers {
        let storage = storage.clone();
        let maintenance = maintenance.clone();
        let cancelled_for_job = cancelled.clone();
        let pair = pairs[index / 2].clone();
        let continuation = continuations[index / 2].clone();
        let start = start.clone();
        let measurement_started = measurement_started.clone();
        let progress = Arc::new(AtomicU64::new(0));
        let progress_for_job = progress.clone();
        let seed = spec.seed;
        let workers = spec.workers;
        jobs.push(WorkerJob::injected(
            format!("worker-{index}"),
            progress,
            move || {
                let _cleanup = clear_current_thread_transaction_on_drop_for_test();
                let mut worker = WorkerContext::new(&storage, seed, index)?;
                if start.wait_for_leader(rendezvous_deadline)? {
                    *measurement_started.lock().map_err(|_| {
                        crate::format_err!("benchmark measurement-start lock is poisoned")
                    })? = Some(Instant::now());
                }
                start.wait(rendezvous_deadline)?;
                let mut report = if workers == 1 {
                    run_write_skew_control_phase(
                        &pair,
                        &mut worker,
                        &maintenance,
                        &cancelled_for_job,
                        &progress_for_job,
                        PhaseLimit::Schedules(schedules),
                        rendezvous_deadline,
                    )?
                } else {
                    run_write_skew_phase(
                        &pair,
                        &mut worker,
                        &maintenance,
                        &cancelled_for_job,
                        &progress_for_job,
                        PhaseLimit::Schedules(schedules),
                        &continuation,
                        rendezvous_deadline,
                    )?
                };
                report.index = index;
                ensure!(
                    worker.state.active_transaction().is_none(),
                    "worker {index} leaked an active transaction"
                );
                Ok(report)
            },
        ));
    }
    before_workers(&maintenance);
    let reports = supervise_jobs(
        spec,
        "fixed-write-skew",
        jobs,
        StallWatchdog::new(stall_timeout),
        cancelled,
        &rendezvous_list(&pairs, Some(start)),
    )?;
    maintenance.final_barrier()?;
    let effective_elapsed = measurement_started
        .lock()
        .map_err(|_| crate::format_err!("benchmark measurement-start lock is poisoned"))?
        .context("benchmark measurement never started")?
        .elapsed();
    finish_cell(
        spec,
        &storage,
        &workload,
        &maintenance,
        &baseline,
        version_start,
        reports,
        effective_elapsed,
        effective_elapsed,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_cell(
    spec: &CellSpec,
    storage: &BenchmarkStorage,
    workload: &WorkloadState,
    maintenance: &MaintenanceGate,
    baseline: &MeasurementBaseline,
    version_start: VersionCounterSnapshot,
    mut reports: Vec<WorkerReport>,
    requested_elapsed: Duration,
    effective_elapsed: Duration,
) -> Result<FixedWriteSkewOutcome> {
    reports.sort_by_key(|report| report.index);
    ensure!(
        reports
            .iter()
            .enumerate()
            .all(|(index, report)| report.index == index),
        "benchmark worker reports have missing or duplicate identities"
    );
    let worker_metrics = reports
        .iter()
        .map(|report| report.metrics.clone())
        .collect::<Vec<_>>();
    let mut merged = WorkerMetrics::default();
    let mut combined = WorkerReport::default();
    for report in reports {
        merged.merge(&report.metrics)?;
        merge_report(&mut combined, report)?;
    }
    {
        let _attempt_guard = maintenance.attempt_guard()?;
        workload.validate(storage, baseline, merged.counts())?;
        if spec.workload == WorkloadKind::DisjointWrites {
            let worker_commits = worker_metrics
                .iter()
                .map(|metrics| metrics.counts().committed_operations)
                .collect::<Vec<_>>();
            workload.validate_disjoint_worker_commits(storage, baseline, &worker_commits)?;
        }
    }
    let restore = if spec.workload == WorkloadKind::WriteSkew {
        Some(combined.restore.restore_metrics()?)
    } else {
        None
    };
    if let Some(restore) = &restore {
        ensure!(
            merged.counts().committed_operations
                == combined
                    .schedules
                    .checked_mul(2)
                    .context("write-skew logical-operation count overflow")?,
            "write-skew schedules did not commit two logical operations each"
        );
        ensure!(
            restore.counts.committed_operations == combined.schedules,
            "write-skew schedules did not commit one restore each"
        );
    }
    storage.validate_lifecycle()?;
    let version_end = storage.version_counter_snapshot()?;
    let (gc, barrier_pruned) = maintenance.metrics()?;
    ensure!(
        matches!(
            gc.policy_mode.as_str(),
            "current-state-only" | "mvcc-compliant"
        ),
        "benchmark reported unknown GC policy mode {}",
        gc.policy_mode
    );
    let versions = version_metrics_between(version_start, version_end, barrier_pruned)?;
    let in_place = in_place_metrics_between(version_start, version_end)?;
    let mvcc_gc = mvcc_gc_metrics_between(version_start, version_end)?;
    let anomalous_conflict = workload.anomalous_conflict(merged.counts());
    let metrics = CellMetrics::from_workers(
        &worker_metrics,
        CellAggregateInput {
            requested_elapsed,
            effective_elapsed,
            gc,
            versions,
            in_place: Some(in_place),
            mvcc_gc,
            schedules: (spec.workload == WorkloadKind::WriteSkew).then_some(combined.schedules),
            restore,
            anomalous_conflict,
        },
    )?;
    metrics.validate_finite()?;
    Ok(FixedWriteSkewOutcome {
        record: CellRecord {
            schema_version: SCHEMA_VERSION,
            spec: spec.clone(),
            metrics,
        },
        schedules: combined.schedules,
        observed_pairs: combined.observed_pairs,
        final_pairs: combined.final_pairs,
    })
}

pub(super) fn version_metrics_between(
    start: VersionCounterSnapshot,
    end: VersionCounterSnapshot,
    barrier_pruned: u64,
) -> Result<VersionMetrics> {
    Ok(VersionMetrics {
        created: end
            .created
            .checked_sub(start.created)
            .context("benchmark MVCC created-version counter regressed")?,
        opportunistically_pruned: end
            .opportunistically_pruned
            .checked_sub(start.opportunistically_pruned)
            .context("benchmark opportunistic-pruning counter regressed")?,
        barrier_pruned,
        resident_after_final_barrier: end.resident,
    })
}

pub(super) fn in_place_metrics_between(
    start: VersionCounterSnapshot,
    end: VersionCounterSnapshot,
) -> Result<InPlaceMetrics> {
    use crate::runtime::transaction::home_versions::HomeStoreCountersSnapshot;
    use crate::runtime::transaction::version_store::VersionStoreKind;
    use crate::runtime::transaction::{LoggingScheme, SelectedLoggingScheme};
    let version_store = match <SelectedLoggingScheme as LoggingScheme>::VERSION_STORE {
        VersionStoreKind::None => "none",
        VersionStoreKind::PreImage => "pre-image",
        VersionStoreKind::DelayedInstall => "delayed-install",
    };
    let mut metrics = InPlaceMetrics {
        version_store: version_store.into(),
        ..InPlaceMetrics::default()
    };
    match (start.home_store, end.home_store) {
        (Some(start), Some(end)) => {
            let window = CounterWindow::between(
                &start.fields(),
                &end.fields(),
                HomeStoreCountersSnapshot::LEVELS,
            )?;
            metrics.totals = window.totals;
            metrics.levels = window.levels;
        }
        (None, None) => {}
        _ => bail!("benchmark home version store appeared or vanished during measurement"),
    }
    // Rule B's counters (the direct-chain registry's, every scheme on
    // offsets) sit beside the store's under their own names.
    match (start.rule_b, end.rule_b) {
        (Some(start), Some(end)) => {
            let window = CounterWindow::between(&start.fields(), &end.fields(), &[])?;
            for (name, total) in window.totals {
                ensure!(
                    metrics.totals.insert(name.clone(), total).is_none(),
                    "benchmark counter {name} is both a store and a rule B counter"
                );
            }
        }
        (None, None) => {}
        _ => bail!("benchmark rule B counters appeared or vanished during measurement"),
    }
    Ok(metrics)
}

/// Step 7's GC-beside-snapshot counters over the window (MVCC builds).
pub(super) fn mvcc_gc_metrics_between(
    start: VersionCounterSnapshot,
    end: VersionCounterSnapshot,
) -> Result<Option<CounterWindow>> {
    #[cfg(feature = "transaction-mvcc")]
    {
        use crate::runtime::transaction::mvcc::MvccGcSnapshotCounters;
        return CounterWindow::between(
            &start.mvcc_gc.fields(),
            &end.mvcc_gc.fields(),
            MvccGcSnapshotCounters::LEVELS,
        )
        .map(Some);
    }
    #[cfg(not(feature = "transaction-mvcc"))]
    {
        let _ = (start, end);
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::transaction::benchmark::config::{
        BackendKind, BenchmarkRequest, CellSpec, WorkloadKind, compiled_concurrency_control_name,
        compiled_policy_name, compiled_transaction_features, compiled_visibility_mode,
    };
    use crate::runtime::transaction::benchmark::workload::DeterministicRng;
    use std::string::ToString;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use std::vec::Vec;

    fn request(gc_commit_interval: u64) -> BenchmarkRequest {
        BenchmarkRequest {
            schema_version: 2,
            expected_policy: compiled_policy_name().to_string(),
            warmup_ms: 5,
            measure_ms: 20,
            repetitions: 1,
            backends: vec![BackendKind::Vmemory],
            workloads: vec![WorkloadKind::WriteSkew],
            workers: vec![2],
            seed: 0x5eed,
            gc_commit_interval,
            include_tfunc_control: false,
            data_kinds: vec![crate::runtime::transaction::benchmark::config::DataKind::LinearMemory],
            read_ratios: vec![0],
            gc: true,
        }
    }

    fn spec(workload: WorkloadKind, workers: usize) -> CellSpec {
        CellSpec {
            policy: compiled_policy_name().to_string(),
            visibility_mode: compiled_visibility_mode().to_string(),
            concurrency_control: compiled_concurrency_control_name().to_string(),
            logging_scheme: crate::runtime::transaction::benchmark::config::compiled_logging_scheme_name()
                .to_string(),
            addressing: "table".to_string(),
            compiled_features: compiled_transaction_features()
                .iter()
                .map(|feature| (*feature).to_string())
                .collect(),
            backend: BackendKind::Vmemory,
            workload,
            data_kind: crate::runtime::transaction::benchmark::config::DataKind::LinearMemory,
            read_ratio_percent: None,
            gc: true,
            workers,
            repetition: 0,
            seed: 0x5eed,
        }
    }

    #[test]
    fn cell_failure_exposes_its_structured_phase_and_cell() {
        let spec = spec(WorkloadKind::ReadOnly, 2);
        let error = cell_failure(&spec, "warmup-and-measurement", "injected failure".into());

        let failure = cell_failure_record(&error).expect("missing typed cell failure");
        assert_eq!(failure.phase, "warmup-and-measurement");
        assert_eq!(failure.cell.as_ref(), Some(&spec));
        assert_eq!(failure.message, "injected failure");
    }

    #[test]
    fn retry_backoff_is_bounded_and_resets() {
        let mut rng = DeterministicRng::new(5, 0);
        for aborts in 0..64 {
            assert!(retry_delay(&mut rng, aborts) <= Duration::from_micros(64));
        }
        assert!(retry_delay(&mut rng, 0) <= Duration::from_micros(1));
    }

    #[test]
    fn cadence_barrier_defers_while_an_attempt_is_active() {
        use std::sync::mpsc::{RecvTimeoutError, channel};

        let storage = BenchmarkStorage::new(BackendKind::Vmemory).unwrap();
        let maintenance = Arc::new(MaintenanceGate::new(storage, 1).unwrap());
        let attempt = maintenance.attempt_guard().unwrap();
        let worker_maintenance = maintenance.clone();
        let (done_tx, done_rx) = channel();
        let worker = std::thread::spawn(move || {
            done_tx
                .send(worker_maintenance.after_write_commit())
                .unwrap();
        });

        let completed_while_attempt_active = match done_rx.recv_timeout(Duration::from_millis(100))
        {
            Ok(result) => Some(result),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => panic!("cadence-barrier worker disconnected"),
        };
        drop(attempt);
        worker.join().unwrap();

        completed_while_attempt_active
            .expect("cadence barrier blocked behind an active attempt")
            .unwrap();
        assert_eq!(maintenance.metrics().unwrap().0.barriers, 0);

        maintenance.after_write_commit().unwrap();
        assert_eq!(maintenance.metrics().unwrap().0.barriers, 1);
    }

    #[test]
    fn write_skew_invariant_rejects_both_cleared() {
        assert!(validate_write_skew_pair(0, 0).is_err());
        validate_write_skew_pair(0, 1).unwrap();
        validate_write_skew_pair(1, 0).unwrap();
    }

    #[test]
    fn write_skew_oracle_reuses_open_state_during_another_pair_publication() {
        use crate::runtime::transaction::current_thread_transaction_for_test;
        use std::sync::mpsc::channel;

        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let mut cell = spec(WorkloadKind::WriteSkew, 4);
        cell.backend = BackendKind::FileBacked;
        let storage = BenchmarkStorage::new(cell.backend).unwrap();
        let _workload = WorkloadState::initialize(&storage, &cell).unwrap();
        let maintenance = Arc::new(MaintenanceGate::new(storage.clone(), 1_000_000).unwrap());
        let pairs = make_write_skew_pairs(4, &Arc::new(AtomicBool::new(false))).unwrap();
        let mut observer = WorkerContext::new(&storage, cell.seed, 0).unwrap();
        storage.begin(&mut observer.state).unwrap();
        storage
            .stage_u64(&mut observer.state, pairs[0].addresses[0], 0)
            .unwrap();
        assert!(matches!(
            storage.finish_attempt(&mut observer.state, Ok(())).unwrap(),
            AttemptOutcome::Committed(())
        ));

        let (ready_tx, ready_rx) = channel();
        let (release_tx, release_rx) = channel();
        let peer_storage = storage.clone();
        let peer_maintenance = maintenance.clone();
        let peer_pair = pairs[1].clone();
        let peer = thread::spawn(move || -> Result<()> {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let mut worker = WorkerContext::new(&peer_storage, cell.seed, 2)?;
            let _attempt_guard = peer_maintenance.attempt_guard()?;
            peer_storage.begin(&mut worker.state)?;
            let staged = (|| {
                peer_storage.stage_u64(&mut worker.state, peer_pair.addresses[0], 0)?;
                worker.state.prepare_active_publication()?;
                ready_tx.send(())?;
                release_rx.recv()?;
                Ok(())
            })();
            ensure!(matches!(
                peer_storage.finish_attempt(&mut worker.state, staged)?,
                AttemptOutcome::Committed(())
            ));
            ensure!(worker.state.active_transaction().is_none());
            ensure!(current_thread_transaction_for_test().is_none());
            Ok(())
        });
        // The peer opens a file-backed worker and prepares a real durable
        // publication before it signals, so a loaded machine can delay the
        // signal by seconds. The bound only catches a hung peer; a peer that
        // fails drops `ready_tx`, and its own error is reported instead.
        match ready_rx.recv_timeout(Duration::from_secs(120)) {
            Ok(()) => {}
            Err(RecvTimeoutError::Disconnected) => {
                let error = match peer.join() {
                    Ok(result) => format!("{:?}", result.err()),
                    Err(_) => "peer panicked".to_string(),
                };
                panic!("peer failed before holding its publication: {error}");
            }
            Err(RecvTimeoutError::Timeout) => {
                panic!("peer did not prepare its publication within 120 s")
            }
        }

        // Pin the exact old failure condition without scheduler timing: the
        // other pair owns a real publication lease until explicitly released.
        // Cold restoration refuses it; a worker state opened now joins the
        // live cohort authority instead of restoring it.
        let cold_error = storage
            .cold_open_durable_log_for_test()
            .err()
            .map(|error| format!("{error:#}"));
        let joined = storage
            .new_transaction_state()
            .map(|state| state.can_collect_volatile_objects())
            .map_err(|error| format!("{error:#}"));
        let oracle = (|| -> Result<()> {
            ensure!(cold_error.as_deref().is_some_and(|error| {
                error.contains("cold writer restoration requires idle nonquarantined cohort")
            }));
            ensure!(
                joined == Ok(true),
                "state opened during a publication did not join: {joined:?}"
            );
            ensure!(read_pair_with_gate(&pairs[0], &mut observer, &maintenance)? == [0, 1]);
            ensure!(observer.state.active_transaction().is_none());
            ensure!(current_thread_transaction_for_test().is_none());
            ensure!(matches!(
                run_restore_attempt(&pairs[0], &mut observer)?,
                AttemptOutcome::Committed(_)
            ));
            ensure!(read_pair_with_gate(&pairs[0], &mut observer, &maintenance)? == [1, 1]);
            ensure!(observer.state.can_collect_volatile_objects());
            Ok(())
        })();
        // An old-path failure must not strand the deliberately paused writer.
        release_tx.send(()).unwrap();
        peer.join().unwrap().unwrap();
        oracle.unwrap();
        assert!(observer.state.active_transaction().is_none());
        assert!(current_thread_transaction_for_test().is_none());
        // Successful cold restoration now proves the writer lease was released.
        storage.cold_open_durable_log_for_test().unwrap();
        assert!(
            storage
                .new_transaction_state()
                .unwrap()
                .can_collect_volatile_objects()
        );
        storage.validate_lifecycle().unwrap();
    }

    #[test]
    fn file_backed_sixteen_worker_write_skew_preserves_invariant() {
        let mut cell = spec(WorkloadKind::WriteSkew, 16);
        cell.backend = BackendKind::FileBacked;
        let outcome = run_fixed_write_skew_cell(&request(1_000_000), &cell, 4).unwrap();

        assert_eq!(outcome.record.metrics.counts.committed_operations, 64);
        assert_eq!(outcome.schedules, 32);
        assert_eq!(outcome.observed_pairs.len(), 32);
        assert_eq!(outcome.final_pairs.len(), 32);
        for pair in outcome.observed_pairs {
            validate_write_skew_pair(pair[0], pair[1]).unwrap();
        }
        assert!(outcome.final_pairs.iter().all(|pair| *pair == [1, 1]));
        assert_eq!(
            outcome
                .record
                .metrics
                .restore
                .as_ref()
                .unwrap()
                .counts
                .committed_operations,
            32
        );
    }

    /// A worker that completes `ticks` logical operations `interval` apart,
    /// then, if `park`, makes no further progress until it is cancelled.
    fn ticking_job(
        name: &str,
        ticks: u64,
        interval: Duration,
        park: bool,
        cancelled: Arc<AtomicBool>,
        last_tick: Arc<Mutex<Instant>>,
    ) -> WorkerJob {
        let progress = Arc::new(AtomicU64::new(0));
        let progress_for_job = progress.clone();
        WorkerJob::injected(name, progress, move || {
            for _ in 0..ticks {
                thread::sleep(interval);
                *last_tick.lock().unwrap() = Instant::now();
                progress_for_job.fetch_add(1, Ordering::Release);
            }
            while park && !cancelled.load(Ordering::Acquire) {
                thread::park_timeout(Duration::from_millis(10));
            }
            Ok(WorkerReport::default())
        })
    }

    #[test]
    fn stall_watchdog_lets_a_progressing_cell_outlast_its_window() {
        // 40 operations 25 ms apart take at least 1 s, twice the window.
        const STALL: Duration = Duration::from_millis(500);
        let run = |fixed: bool| {
            let cancelled = Arc::new(AtomicBool::new(false));
            let job = ticking_job(
                "ticking-worker",
                40,
                Duration::from_millis(25),
                false,
                cancelled.clone(),
                Arc::new(Mutex::new(Instant::now())),
            );
            let (spec, phase) = (spec(WorkloadKind::WriteSkew, 1), "fixed-write-skew");
            if fixed {
                let deadline = Instant::now() + STALL;
                supervise_jobs(&spec, phase, vec![job], deadline, cancelled, &[])
            } else {
                let watchdog = StallWatchdog::new(STALL);
                supervise_jobs(&spec, phase, vec![job], watchdog, cancelled, &[])
            }
        };

        let started = Instant::now();
        assert_eq!(run(false).unwrap().len(), 1);
        assert!(started.elapsed() >= Duration::from_secs(1));
        // The same run against a fixed deadline of the same length fails.
        let error = format!("{:#}", run(true).unwrap_err());
        assert!(error.contains("cell watchdog timed out"), "{error}");
    }

    #[test]
    fn stall_watchdog_fails_a_stalled_cell_within_its_window() {
        const STALL: Duration = Duration::from_millis(300);
        let cancelled = Arc::new(AtomicBool::new(false));
        let last_tick = Arc::new(Mutex::new(Instant::now()));
        let job = ticking_job(
            "stalling-worker",
            5,
            Duration::from_millis(20),
            true,
            cancelled.clone(),
            last_tick.clone(),
        );

        let error = supervise_jobs(
            &spec(WorkloadKind::WriteSkew, 1),
            "fixed-write-skew",
            vec![job],
            StallWatchdog::new(STALL),
            cancelled.clone(),
            &[],
        )
        .unwrap_err();
        let stalled_for = last_tick.lock().unwrap().elapsed();
        let error = format!("{error:#}");

        assert!(error.contains("no worker progress for 300ms"), "{error}");
        assert!(error.contains("fixed-write-skew"), "{error}");
        assert!(error.contains("stalling-worker=5"), "{error}");
        assert!(cancelled.load(Ordering::Acquire));
        // The watchdog first sees the last operation after it completes, so
        // it cannot fire earlier than one window after it; the upper bound
        // only allows for a loaded host waking the supervisor late.
        assert!(stalled_for >= STALL, "fired after {stalled_for:?}");
        assert!(
            stalled_for < STALL + crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT,
            "fired after {stalled_for:?}"
        );
        std::eprintln!("stall watchdog fired {stalled_for:?} after the last progress");
    }

    #[test]
    fn fixed_write_skew_cell_fails_on_a_stall_within_its_window() {
        use std::sync::mpsc::channel;
        const STALL: Duration = Duration::from_secs(2);

        // A schedule count the cell cannot finish: only the stall ends it.
        let (stalled_tx, stalled_rx) = channel();
        let (release_tx, release_rx) = channel::<()>();
        let mut holder = None;
        let error = run_fixed_write_skew_cell_with(
            &request(1_000_000),
            &spec(WorkloadKind::WriteSkew, 2),
            u64::MAX,
            STALL,
            |gate| {
                let gate = gate.clone();
                holder = Some(thread::spawn(move || {
                    // Stall a cell that is making progress: wait for a few
                    // commits, then hold off every new attempt. The waiting
                    // writer blocks new attempt guards at once, but it may
                    // never get the gate itself: a worker waits for its pair
                    // inside an attempt, and its peer cannot start one. Both
                    // leave the cell without progress from here on, apart
                    // from attempts already past their guard.
                    while gate.maintenance.lock().unwrap().write_commits < 4 {
                        thread::sleep(Duration::from_millis(1));
                    }
                    stalled_tx.send(Instant::now()).unwrap();
                    let _exclusive = gate.attempts.write().unwrap();
                    let _ = release_rx.recv();
                }));
            },
        )
        .err()
        .expect("a stalled fixed cell did not fail");
        let stalled_at = stalled_rx
            .recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)
            .expect("the cell failed before it was stalled");
        let stalled_for = stalled_at.elapsed();
        release_tx.send(()).unwrap();
        holder.unwrap().join().unwrap();
        let error = format!("{error:#}");

        assert!(error.contains("no worker progress for 2s"), "{error}");
        assert!(error.contains("fixed-write-skew"), "{error}");
        // Progress stopped when the stall began, apart from attempts already
        // past their guard, so the watchdog fires about one window later
        // (plus a sixteenth for its sampling); the bound only allows for a
        // loaded host waking the supervisor late.
        assert!(
            stalled_for < STALL + crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT,
            "fired {stalled_for:?} after the stall began"
        );
        std::eprintln!("fixed write-skew stall detected {stalled_for:?} after the stall began");
    }

    #[test]
    fn in_place_counters_report_totals_as_differences_and_levels_at_the_end() {
        use crate::runtime::transaction::home_versions::HomeStoreCountersSnapshot;
        let before = HomeStoreCountersSnapshot {
            installs: 4,
            snapshot_home_reads: 1,
            installs_deferred_by_snapshot: 2,
            preimage_entries_peak: 9,
            ..HomeStoreCountersSnapshot::default()
        };
        let after = HomeStoreCountersSnapshot {
            installs: 10,
            snapshot_home_reads: 3,
            installs_deferred_by_snapshot: 5,
            preimage_entries_peak: 12,
            ..before
        };
        let snapshot = |home_store| VersionCounterSnapshot {
            home_store,
            ..VersionCounterSnapshot::default()
        };

        let metrics = in_place_metrics_between(snapshot(Some(before)), snapshot(Some(after))).unwrap();
        assert_eq!(metrics.totals["installs"], 6);
        assert_eq!(metrics.totals["snapshot_home_reads"], 2);
        assert_eq!(metrics.totals["installs_deferred_by_snapshot"], 3);
        assert_eq!(metrics.totals["images_superseded_uninstalled"], 0);
        assert_eq!(metrics.levels["preimage_entries_peak"], 12);
        assert!(!metrics.totals.contains_key("preimage_entries_peak"));
        let fields = before.fields();
        assert_eq!(metrics.totals.len() + metrics.levels.len(), fields.len());
        for level in HomeStoreCountersSnapshot::LEVELS {
            assert!(fields.iter().any(|(name, _)| name == level), "{level}");
        }
        assert!(in_place_metrics_between(snapshot(Some(after)), snapshot(Some(before))).is_err());
        assert!(in_place_metrics_between(snapshot(None), snapshot(Some(after))).is_err());
        let none = in_place_metrics_between(snapshot(None), snapshot(None)).unwrap();
        assert!(none.totals.is_empty() && none.levels.is_empty());
    }

    #[test]
    fn rule_b_counters_join_the_in_place_totals_with_or_without_a_store() {
        use crate::runtime::transaction::direct_chain::DirectChainCountersSnapshot;
        use crate::runtime::transaction::home_versions::HomeStoreCountersSnapshot;
        let rule_b = |aborted, orphans| {
            Some(DirectChainCountersSnapshot {
                aborted_births_forgotten: aborted,
                orphan_births_dropped: orphans,
            })
        };
        let snapshot = |home_store, rule_b| VersionCounterSnapshot {
            home_store,
            rule_b,
            ..VersionCounterSnapshot::default()
        };
        // Zero on offsets: no store, rule B's totals only.
        let zero =
            in_place_metrics_between(snapshot(None, rule_b(1, 2)), snapshot(None, rule_b(4, 2)))
                .unwrap();
        assert_eq!(zero.totals.len(), 2);
        assert_eq!(zero.totals["aborted_births_forgotten"], 3);
        assert_eq!(zero.totals["orphan_births_dropped"], 0);
        assert!(zero.levels.is_empty());
        // Undo/Redo on offsets: beside the store's counters.
        let store = Some(HomeStoreCountersSnapshot {
            installs: 2,
            ..HomeStoreCountersSnapshot::default()
        });
        let both =
            in_place_metrics_between(snapshot(store, rule_b(0, 0)), snapshot(store, rule_b(2, 1)))
                .unwrap();
        assert_eq!(both.totals["installs"], 0);
        assert_eq!(both.totals["aborted_births_forgotten"], 2);
        assert_eq!(both.totals["orphan_births_dropped"], 1);
        assert_eq!(
            both.totals.len() + both.levels.len(),
            store.unwrap().fields().len() + 2
        );
        assert!(
            in_place_metrics_between(snapshot(None, rule_b(2, 0)), snapshot(None, rule_b(1, 0)))
                .is_err()
        );
        assert!(
            in_place_metrics_between(snapshot(None, None), snapshot(None, rule_b(0, 0))).is_err()
        );
    }

    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn mvcc_gc_counters_report_totals_as_differences_and_maxima_at_the_end() {
        use crate::runtime::transaction::mvcc::MvccGcSnapshotCounters;
        let before = MvccGcSnapshotCounters {
            full_admissions: 2,
            trace_admissions: 1,
            max_snapshot_age: 4,
            ..MvccGcSnapshotCounters::default()
        };
        let after = MvccGcSnapshotCounters {
            full_admissions: 5,
            trace_admissions: 4,
            trace_admissions_with_snapshots: 2,
            max_snapshot_age: 9,
            ..before
        };
        let snapshot = |mvcc_gc| VersionCounterSnapshot {
            mvcc_gc,
            ..VersionCounterSnapshot::default()
        };
        let window = mvcc_gc_metrics_between(snapshot(before), snapshot(after))
            .unwrap()
            .unwrap();
        assert_eq!(window.totals["full_admissions"], 3);
        assert_eq!(window.totals["trace_admissions"], 3);
        assert_eq!(window.totals["trace_admissions_with_snapshots"], 2);
        assert_eq!(window.levels["max_snapshot_age"], 9);
        assert_eq!(
            window.totals.len() + window.levels.len(),
            before.fields().len()
        );
        for level in MvccGcSnapshotCounters::LEVELS {
            assert!(window.levels.contains_key(*level), "{level}");
        }
        assert!(mvcc_gc_metrics_between(snapshot(after), snapshot(before)).is_err());
    }

    #[test]
    fn version_counter_deltas_are_checked_and_keep_final_residency() {
        let start = VersionCounterSnapshot {
            created: 10,
            opportunistically_pruned: 3,
            resident: 0,
            ..VersionCounterSnapshot::default()
        };
        let end = VersionCounterSnapshot {
            created: 17,
            opportunistically_pruned: 5,
            resident: 1,
            ..VersionCounterSnapshot::default()
        };
        let metrics = version_metrics_between(start, end, 4).unwrap();
        assert_eq!(metrics.created, 7);
        assert_eq!(metrics.opportunistically_pruned, 2);
        assert_eq!(metrics.barrier_pruned, 4);
        assert_eq!(metrics.resident_after_final_barrier, 1);
        assert!(version_metrics_between(end, start, 0).is_err());
    }

    #[test]
    fn write_skew_two_workers_preserves_invariant() {
        let outcome =
            run_fixed_write_skew_cell(&request(1), &spec(WorkloadKind::WriteSkew, 2), 20).unwrap();

        assert_eq!(outcome.record.metrics.counts.committed_operations, 40);
        assert!(outcome.record.metrics.counts.conflict_aborts >= 1);
        assert_eq!(outcome.schedules, 20);
        assert!(outcome.observed_pairs.iter().all(|pair| *pair != [0, 0]));
        assert!(outcome.final_pairs.iter().all(|pair| *pair == [1, 1]));
        let restore = outcome.record.metrics.restore.as_ref().unwrap();
        assert_eq!(restore.counts.committed_operations, 20);
        assert!(outcome.record.metrics.gc.barriers >= 21);
    }

    #[test]
    fn parallel_write_skew_pairs_preserve_invariant() {
        let outcome = run_fixed_write_skew_cell(
            &request(1_000_000_000),
            &spec(WorkloadKind::WriteSkew, 4),
            2_000,
        )
        .unwrap();

        assert_eq!(outcome.record.metrics.counts.committed_operations, 8_000);
        assert_eq!(outcome.schedules, 4_000);
        assert!(outcome.observed_pairs.iter().all(|pair| *pair != [0, 0]));
        assert!(outcome.final_pairs.iter().all(|pair| *pair == [1, 1]));
    }

    #[test]
    fn parallel_write_skew_survives_frequent_gc_barriers() {
        let outcome =
            run_fixed_write_skew_cell(&request(3), &spec(WorkloadKind::WriteSkew, 4), 40).unwrap();

        assert_eq!(outcome.schedules, 80);
        assert!(outcome.record.metrics.gc.barriers >= 2);
    }

    #[test]
    fn write_skew_one_worker_is_sequential_control() {
        let outcome =
            run_fixed_write_skew_cell(&request(2), &spec(WorkloadKind::WriteSkew, 1), 20).unwrap();

        assert_eq!(outcome.record.metrics.counts.committed_operations, 40);
        assert_eq!(outcome.record.metrics.counts.conflict_aborts, 0);
        assert_eq!(outcome.schedules, 20);
        assert!(outcome.observed_pairs.iter().all(|pair| *pair != [0, 0]));
        assert!(outcome.final_pairs.iter().all(|pair| *pair == [1, 1]));
        assert_eq!(
            outcome
                .record
                .metrics
                .restore
                .as_ref()
                .unwrap()
                .counts
                .conflict_aborts,
            0
        );
    }

    #[test]
    fn watchdog_names_cell_phase_and_last_progress() {
        let progress = Arc::new(AtomicU64::new(7));
        let job = WorkerJob::injected("parked-worker", progress, || {
            std::thread::park_timeout(Duration::from_millis(250));
            Ok(WorkerReport::default())
        });

        let error = supervise_test_jobs(
            &spec(WorkloadKind::ReadOnly, 1),
            "measurement",
            vec![job],
            Duration::from_millis(20),
            Duration::from_millis(30),
            Arc::new(AtomicBool::new(false)),
            Vec::new(),
        )
        .unwrap_err();
        let error = format!("{error:#}");

        assert!(error.contains("measurement"), "{error}");
        assert!(error.contains("read-only"), "{error}");
        assert!(error.contains("parked-worker=7"), "{error}");
    }

    #[test]
    fn incorrect_measured_read_only_checksum_fails_cell() {
        let cell = spec(WorkloadKind::ReadOnly, 1);
        let storage = BenchmarkStorage::new(cell.backend).unwrap();
        let workload = Arc::new(WorkloadState::initialize(&storage, &cell).unwrap());
        let maintenance = Arc::new(MaintenanceGate::new(storage.clone(), 4).unwrap());
        let mut selection = DeterministicRng::new(cell.seed, 0);
        let selected_addr = (selection.next_u64() % 256) * 64;
        let mut corrupting = storage.new_transaction_state().unwrap();
        storage.begin(&mut corrupting).unwrap();
        let value = storage.read_u64(&mut corrupting, selected_addr).unwrap();
        storage
            .stage_u64(&mut corrupting, selected_addr, value.wrapping_add(1))
            .unwrap();
        assert!(matches!(
            storage.finish_attempt(&mut corrupting, Ok(())).unwrap(),
            AttemptOutcome::Committed(())
        ));
        let cancelled = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU64::new(0));
        let job = {
            let storage = storage.clone();
            let workload = workload.clone();
            let maintenance = maintenance.clone();
            let cancelled = cancelled.clone();
            let progress_for_job = progress.clone();
            WorkerJob::injected("checksum-worker", progress, move || {
                let _cleanup = clear_current_thread_transaction_on_drop_for_test();
                let mut worker = WorkerContext::new(&storage, cell.seed, 0)?;
                run_standard_phase(
                    &workload,
                    &mut worker,
                    &maintenance,
                    &cancelled,
                    &progress_for_job,
                    Instant::now() + Duration::from_millis(5),
                )
            })
        };

        let error = supervise_test_jobs(
            &cell,
            "measurement",
            vec![job],
            Duration::from_millis(10),
            Duration::from_millis(100),
            cancelled,
            Vec::new(),
        )
        .unwrap_err();

        assert!(format!("{error:#}").contains("read-only checksum"));
    }

    struct FailAfterOneSpawn {
        attempts: usize,
    }

    impl WorkerSpawner for FailAfterOneSpawn {
        fn spawn(&mut self, name: String, run: WorkerThreadFn) -> std::io::Result<JoinHandle<()>> {
            if self.attempts == 1 {
                return Err(std::io::Error::other("injected worker spawn failure"));
            }
            self.attempts += 1;
            thread::Builder::new().name(name).spawn(run)
        }
    }

    #[test]
    fn partial_spawn_failure_cancels_and_drains_started_worker() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let rendezvous = Arc::new(CancellableRendezvous::new(2, cancelled.clone()));
        let first_exited = Arc::new(AtomicBool::new(false));
        let waiting = {
            let rendezvous = rendezvous.clone();
            let first_exited = first_exited.clone();
            WorkerJob::injected("started-worker", Arc::new(AtomicU64::new(0)), move || {
                let result = rendezvous.wait(Instant::now() + Duration::from_secs(1));
                first_exited.store(true, Ordering::Release);
                result?;
                Ok(WorkerReport::default())
            })
        };
        let never_started =
            WorkerJob::injected("unstarted-worker", Arc::new(AtomicU64::new(0)), || {
                Ok(WorkerReport::default())
            });
        let mut spawner = FailAfterOneSpawn { attempts: 0 };
        let started = Instant::now();

        let error = supervise_jobs_with_spawner(
            &spec(WorkloadKind::ReadOnly, 2),
            "warmup-and-measurement",
            vec![waiting, never_started],
            Instant::now() + Duration::from_millis(100),
            cancelled.clone(),
            &[rendezvous],
            &mut spawner,
        )
        .unwrap_err();

        assert!(format!("{error:#}").contains("injected worker spawn failure"));
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(cancelled.load(Ordering::Acquire));
        assert!(first_exited.load(Ordering::Acquire));
    }

    #[test]
    fn extreme_duration_returns_error_without_panicking() {
        let mut extreme = request(4);
        extreme.warmup_ms = u64::MAX;
        extreme.measure_ms = u64::MAX;

        let outcome = catch_unwind(AssertUnwindSafe(|| {
            run_cell(&extreme, &spec(WorkloadKind::ReadOnly, 1))
        }));

        assert!(outcome.is_ok(), "extreme duration panicked");
        let error = outcome.unwrap().unwrap_err();
        assert!(format!("{error:#}").contains("duration"));
    }

    #[test]
    fn paired_worker_panic_cancels_rendezvous_peer() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let rendezvous = Arc::new(CancellableRendezvous::new(2, cancelled.clone()));
        let peer_error = Arc::new(Mutex::new(None));
        let peer_exited = Arc::new(AtomicBool::new(false));

        let waiting = {
            let rendezvous = rendezvous.clone();
            let peer_error = peer_error.clone();
            let peer_exited = peer_exited.clone();
            WorkerJob::injected("waiting-peer", Arc::new(AtomicU64::new(0)), move || {
                let result = rendezvous.wait(Instant::now() + Duration::from_secs(1));
                *peer_error.lock().unwrap() = result.as_ref().err().map(ToString::to_string);
                peer_exited.store(true, Ordering::Release);
                result?;
                Ok(WorkerReport::default())
            })
        };
        let panicking = WorkerJob::injected(
            "panicking-peer",
            Arc::new(AtomicU64::new(0)),
            || -> crate::Result<WorkerReport> { panic!("injected paired-worker panic") },
        );

        let error = supervise_test_jobs(
            &spec(WorkloadKind::WriteSkew, 2),
            "measurement",
            vec![waiting, panicking],
            Duration::from_secs(1),
            Duration::from_millis(100),
            cancelled,
            vec![rendezvous],
        )
        .unwrap_err();

        assert!(format!("{error:#}").contains("injected paired-worker panic"));
        assert!(peer_exited.load(Ordering::Acquire));
        assert!(
            peer_error
                .lock()
                .unwrap()
                .as_deref()
                .is_some_and(|error| error.contains("cancel"))
        );
    }

    #[test]
    fn pre_phase_worker_failure_cancels_waiting_peer() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let phases = Arc::new(CellPhases::new(2, cancelled.clone()));
        let peer_error = Arc::new(Mutex::new(None));
        let peer_exited = Arc::new(AtomicBool::new(false));

        let waiting = {
            let phases = phases.clone();
            let peer_error = peer_error.clone();
            let peer_exited = peer_exited.clone();
            WorkerJob::injected(
                "phase-waiting-peer",
                Arc::new(AtomicU64::new(0)),
                move || {
                    let result = phases.begin_warmup(
                        Duration::from_millis(10),
                        Instant::now() + Duration::from_secs(1),
                    );
                    *peer_error.lock().unwrap() = result.as_ref().err().map(ToString::to_string);
                    peer_exited.store(true, Ordering::Release);
                    result?;
                    Ok(WorkerReport::default())
                },
            )
        };
        let panicking = WorkerJob::injected(
            "pre-phase-panicking-peer",
            Arc::new(AtomicU64::new(0)),
            || -> crate::Result<WorkerReport> { panic!("injected pre-phase panic") },
        );

        let started = Instant::now();
        let error = supervise_test_jobs(
            &spec(WorkloadKind::ReadOnly, 2),
            "warmup-and-measurement",
            vec![waiting, panicking],
            Duration::from_secs(1),
            Duration::from_millis(100),
            cancelled,
            vec![phases.rendezvous()],
        )
        .unwrap_err();

        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(format!("{error:#}").contains("injected pre-phase panic"));
        assert!(peer_exited.load(Ordering::Acquire));
        assert!(
            peer_error
                .lock()
                .unwrap()
                .as_deref()
                .is_some_and(|error| error.contains("cancel"))
        );
    }

    #[test]
    fn short_parallel_cell_runs_and_validates() {
        let record = run_cell(&request(4), &spec(WorkloadKind::DisjointWrites, 2)).unwrap();
        assert!(record.metrics.counts.committed_operations > 0);
        assert!(!record.metrics.anomalous_conflict);
    }

    #[test]
    fn short_parallel_non_skew_cell_supports_odd_worker_count() {
        let record = run_cell(&request(4), &spec(WorkloadKind::DisjointWrites, 3)).unwrap();
        assert!(record.metrics.counts.committed_operations > 0);
        assert!(!record.metrics.anomalous_conflict);
    }
}
