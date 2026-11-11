//! Process-local scheduling; durable cycle authority stays in the existing log.

use super::{Store, StoreOpaque};
use crate::prelude::*;
use crate::{TransactionPersistentGcConfig, TransactionPersistentGcReport};
use std::time::Instant;

mod pressure;
use pressure::{PressureSampler, PressureScan};

/// Automatic persistent maintenance at outer typed/untyped function-call
/// boundaries. Unsafe raw calls do not automatically collect their raw values.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransactionPersistentGcSchedule {
    /// Work per boundary/attempt. Incremental collectors require Some(nonzero)
    /// `max_slices`; the synchronous reference collector requires None.
    pub gc: TransactionPersistentGcConfig,
    /// Completed outer calls between cycles; zero selects pressure/request only.
    pub interval_calls: u64,
    /// Host entry/poll attempts between optional metadata samples, including
    /// refused entries. A started sample advances at every attempt. Must be positive.
    pub pressure_check_calls: u64,
    /// Start/drain maintenance if any region's sampled free blocks are at or
    /// below this watermark. This is advisory headroom, not reserved capacity:
    /// a single guest call can allocate arbitrarily much, and fragmentation
    /// can prevent an allocation even above this threshold. Native checked
    /// reservations/refusals remain authoritative. None disables sampling.
    pub free_block_watermark: Option<u64>,
}

impl Default for TransactionPersistentGcSchedule {
    fn default() -> Self {
        let incremental =
            crate::TransactionPersistentCollector::default().supports_incremental_collection();
        Self {
            gc: TransactionPersistentGcConfig {
                interleave_transactions: incremental,
                max_slices: incremental.then_some(8),
                ..Default::default()
            },
            interval_calls: 32,
            pressure_check_calls: 64,
            free_block_watermark: None,
        }
    }
}

impl TransactionPersistentGcSchedule {
    pub(crate) fn validate(self, collector: crate::TransactionPersistentCollector) -> Result<()> {
        collector.validate_gc(self.gc)?;
        ensure!(
            !collector.supports_incremental_collection()
                || self.gc.max_slices.is_some_and(|n| n > 0),
            "automatic persistent GC requires a positive max_slices limit"
        );
        ensure!(
            self.pressure_check_calls > 0,
            "automatic persistent GC requires a positive pressure sampling interval"
        );
        Ok(())
    }
}

/// Last completed rolling observation of storage geometry. Blocks may be read
/// at different host boundaries while transactions run; this is not an atomic
/// snapshot. Free/contiguous counts describe sampled whole native blocks, not
/// unused tails of active chunks, mapped bytes or a reservation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TransactionPersistentGcSpace {
    /// Scoped region slot.
    pub region: u32,
    /// Native mapped block count, including metadata.
    pub total_blocks: u64,
    /// Free blocks outside reserved metadata.
    pub free_blocks: u64,
    /// Largest run of adjacent blocks sampled free, possibly at different times.
    pub largest_free_run: u64,
}

/// A pre-call refusal: the guest function has not executed. Retrying a normal
/// typed/untyped call advances maintenance again. Maintenance errors after an
/// executed call are instead reported through the Store's GC status.
#[derive(Debug)]
pub struct TransactionPersistentGcBackpressure {
    /// Why execution was deferred.
    pub reason: String,
}
impl core::fmt::Display for TransactionPersistentGcBackpressure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "automatic persistent GC deferred the application call before execution: {}",
            self.reason
        )
    }
}
impl std::error::Error for TransactionPersistentGcBackpressure {}

/// Observable process-local scheduling state. Counters reset on configuring a
/// schedule; durable GC progress is recovered independently from its manifest.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TransactionPersistentGcStatus {
    /// Whether automatic scheduling is configured.
    pub enabled: bool,
    /// An explicit/periodic/pressure request awaits service.
    pub requested: bool,
    /// idle, requested, capture, mark, seal, reclaim, recovery, or pressure.
    pub phase: &'static str,
    /// Whether this host boundary currently permits ordinary transactions.
    pub transactions_allowed: bool,
    /// Latest sampled watermark condition.
    pub pressure: bool,
    /// A completed pressured cycle did not restore the watermark. Further
    /// automatic cycles wait for changed sampled geometry or an explicit request.
    pub pressure_hold: bool,
    /// Completed outer host calls, including trapped calls.
    pub application_calls: u64,
    /// Automatic maintenance invocations.
    pub maintenance_calls: u64,
    /// Cycles completed by automatic invocations in this process.
    pub completed_cycles: u64,
    /// Application entries deferred before guest execution.
    pub deferred_calls: u64,
    /// Number of raw block metadata entries sampled by the pressure policy.
    pub sampled_blocks: u64,
    /// Time spent sampling storage metadata, outside GC slice budgets.
    pub sampling_nanos: u64,
    /// Longest automatic GC invocation, excluding pressure probes.
    pub max_maintenance_nanos: u64,
    /// Successful reclamation bytes reported under control authority.
    pub retired_bytes: u64,
    /// Successful GC metadata payload bytes; excludes record framing/backend IO.
    pub metadata_bytes: u64,
    /// Complete encoded object bytes copied by successful maintenance calls.
    pub copied_bytes: u64,
    /// Latest maintenance error. Cleared by a successful maintenance invocation.
    pub last_error: Option<String>,
    /// Last successful invocation, including its byte/work and copy counters.
    pub last_report: Option<TransactionPersistentGcReport>,
    /// Last completed per-region rolling whole-block observation.
    pub space: Vec<TransactionPersistentGcSpace>,
}

#[derive(Default)]
pub(super) struct AutomaticGc {
    config: Option<TransactionPersistentGcSchedule>,
    status: TransactionPersistentGcStatus,
    since_cycle: u64,
    since_probe: u64,
    running: bool,
    observation_failed: bool,
    pressure_sampler: PressureSampler,
}

impl<T> Store<T> {
    /// Configure automatic persistent GC for checked storage. None disables
    /// scheduling without abandoning a pending durable cycle; such a cycle
    /// still needs manual completion or re-enabled scheduling.
    ///
    /// Maintenance runs outside guest frames, after returned references have
    /// been rooted. A post-call failure is recorded in the status and preserves
    /// the call's original success/trap. If more exclusive maintenance is needed,
    /// the next call advances it and can return TransactionPersistentGcBackpressure
    /// before executing the guest. Retry then advances another bounded step.
    ///
    /// Budgets do not impose a wall-clock/RAM bound. Pressure probes read at
    /// most 1024 block metadata entries per batch. A probe starts at the
    /// configured attempt interval and continues at each host attempt. The
    /// initial observation defers execution until complete or a single batch
    /// observes more than the watermark of free blocks in every region. This
    /// headroom witness permits entry without publishing partial geometry.
    /// Failed probes and post-collection refreshes still require completion.
    /// Later probes may span calls while pressure is clear; their geometry is a
    /// rolling observation, not an atomic snapshot or capacity reservation.
    /// A pressured completion discards any partial probe and starts a fresh
    /// one while execution remains deferred.
    /// An unmet watermark after completion holds entries without repeating GC
    /// until a probe observes changed geometry, or the host requests/reconfigures.
    /// Scheduling is process-local: re-enable it after reopening storage; an
    /// existing incomplete durable cycle is then serviced before new execution.
    pub fn set_transaction_persistent_gc_schedule(
        &mut self,
        config: Option<TransactionPersistentGcSchedule>,
    ) -> Result<()> {
        if let Some(config) = config {
            config.validate(self.inner.selected_persistent_collector())?;
            ensure!(
                self.inner
                    .transaction_checked_module
                    .as_ref()
                    .is_some_and(|c| c.ready),
                "automatic persistent GC requires checked module storage"
            );
            self.inner
                .transaction_state()
                .shared_region_runtime_for_publication()
                .context("automatic persistent GC requires a shared runtime")?
                .with_gc_observation(|| Ok(()))?;
        }
        ensure!(
            self.inner.transaction_extern_scope_depth == 0,
            "configure persistent GC outside an application call"
        );
        self.inner.transaction_gc_schedule = AutomaticGc {
            config,
            status: TransactionPersistentGcStatus {
                enabled: config.is_some(),
                ..Default::default()
            },
            // The first outer call samples configured pressure before execution.
            since_probe: config.map_or(0, |c| c.pressure_check_calls),
            ..Default::default()
        };
        Ok(())
    }

    /// Latch an automatic cycle request. No storage is changed here.
    pub fn request_transaction_persistent_gc(&mut self) -> Result<()> {
        ensure!(
            self.inner.transaction_gc_schedule.config.is_some(),
            "automatic persistent GC is not configured"
        );
        self.inner.transaction_gc_schedule.status.requested = true;
        self.inner.transaction_gc_schedule.status.pressure_hold = false;
        self.inner
            .transaction_gc_schedule
            .pressure_sampler
            .after_collection = false;
        Ok(())
    }

    /// Read scheduling/error/cost information without scanning storage.
    pub fn transaction_persistent_gc_status(&self) -> TransactionPersistentGcStatus {
        self.inner.transaction_gc_status()
    }

    /// Service one bounded maintenance invocation from an idle host/event loop.
    /// This is useful after the last application call; scheduling has no
    /// background thread. An active cycle progresses even if marking admits
    /// transactions. Errors from maintenance are recorded in the returned status.
    pub fn poll_transaction_persistent_gc(&mut self) -> Result<TransactionPersistentGcStatus> {
        let config = self
            .inner
            .transaction_gc_schedule
            .config
            .context("automatic persistent GC is not configured")?;
        ensure!(
            self.inner.transaction_extern_scope_depth == 0
                && !self.inner.transaction_gc_schedule.running
                && unsafe { *self.inner.vm_store_context().stack_limit.get() == usize::MAX }
                && self
                    .inner
                    .transaction_state()
                    .can_collect_volatile_objects(),
            "poll persistent GC outside active application execution"
        );
        self.inner.transaction_gc_schedule.since_probe = self
            .inner
            .transaction_gc_schedule
            .since_probe
            .saturating_add(1);
        if config.free_block_watermark.is_some()
            && (self.inner.transaction_gc_schedule.since_probe >= config.pressure_check_calls
                || self.inner.transaction_gc_schedule.observation_failed
                || self
                    .inner
                    .transaction_gc_schedule
                    .pressure_sampler
                    .pending())
        {
            if let Err(error) = self.inner.transaction_gc_sample_space() {
                self.inner.transaction_gc_schedule.status.last_error = Some(format!("{error:#}"));
                self.inner.transaction_gc_schedule.observation_failed = true;
                return Ok(self.inner.transaction_gc_status());
            }
        }
        if self.inner.transaction_gc_sampling_blocks_admission()
            || self.inner.transaction_gc_schedule.observation_failed
        {
            return Ok(self.inner.transaction_gc_status());
        }
        if self.inner.transaction_gc_schedule.status.pressure
            && !self.inner.transaction_gc_schedule.status.pressure_hold
        {
            self.inner.transaction_gc_schedule.status.requested = true;
        }
        if self.inner.transaction_gc_schedule.status.pressure_hold {
            return Ok(self.inner.transaction_gc_status());
        }
        self.inner.transaction_gc_tick();
        Ok(self.inner.transaction_gc_status())
    }
}

impl StoreOpaque {
    fn transaction_gc_admission_open(&self) -> bool {
        self.transaction_state()
            .shared_region_runtime_for_publication()
            .is_none_or(|runtime| runtime.ensure_durable_gc_mutation_allowed().is_ok())
    }

    fn transaction_gc_status(&self) -> TransactionPersistentGcStatus {
        let mut status = self.transaction_gc_schedule.status.clone();
        status.phase = self.transaction_state().durable_gc_phase();
        if status.phase == "idle" && status.requested {
            status.phase = "requested";
        }
        if status.phase == "idle" && status.pressure_hold {
            status.phase = "pressure";
        }
        status.transactions_allowed = self.transaction_gc_admission_open()
            && !status.pressure
            && !status.requested
            && !self.transaction_gc_schedule.observation_failed
            && !self.transaction_gc_sampling_blocks_admission();
        status
    }

    fn transaction_gc_outer_boundary(&self) -> bool {
        self.transaction_extern_scope_depth == 1
            && !self.transaction_gc_schedule.running
            && unsafe { *self.vm_store_context().stack_limit.get() == usize::MAX }
            && self.transaction_state().can_collect_volatile_objects()
    }

    fn transaction_gc_sampling_blocks_admission(&self) -> bool {
        self.transaction_gc_schedule
            .config
            .is_some_and(|c| c.free_block_watermark.is_some())
            && self
                .transaction_gc_schedule
                .pressure_sampler
                .blocks_admission()
    }

    fn transaction_gc_sample_space(&mut self) -> Result<()> {
        let start = Instant::now();
        let runtime = self
            .transaction_state()
            .shared_region_runtime_for_publication()
            .context("pressure sampling requires shared runtime")?
            .clone();
        let watermark = self
            .transaction_gc_schedule
            .config
            .and_then(|c| c.free_block_watermark);
        let mut sampled = 0;
        let result = runtime.with_gc_observation(|| {
            if self.transaction_gc_schedule.pressure_sampler.scan.is_none() {
                let reader = self.transaction_state().durable_gc_page_reader()?;
                self.transaction_gc_schedule.pressure_sampler.scan =
                    Some(PressureScan::new(reader)?);
            }
            self.transaction_gc_schedule
                .pressure_sampler
                .scan
                .as_mut()
                .unwrap()
                .step(&mut sampled, watermark)
        });
        let scheduler = &mut self.transaction_gc_schedule;
        scheduler.status.sampled_blocks = scheduler.status.sampled_blocks.saturating_add(sampled);
        scheduler.status.sampling_nanos =
            scheduler.status.sampling_nanos.saturating_add(nanos(start));
        let spaces = match result {
            Ok((Some(spaces), _)) => spaces,
            Ok((None, headroom)) => {
                // Only initial admission can use a current-batch lower bound.
                // Errors, pressure holds, and post-GC refreshes need a complete
                // observation. The rolling public geometry stays untouched.
                if headroom
                    && !scheduler.pressure_sampler.initialized
                    && !scheduler.observation_failed
                    && !scheduler.pressure_sampler.after_collection
                    && !scheduler.status.pressure
                    && !scheduler.status.pressure_hold
                {
                    scheduler.pressure_sampler.initialized = true;
                }
                return Ok(());
            }
            Err(error) => {
                // Failed batches never leave a partially trusted cursor behind.
                scheduler.pressure_sampler.scan = None;
                return Err(error);
            }
        };
        scheduler.pressure_sampler.scan = None;
        scheduler.pressure_sampler.initialized = true;
        if scheduler.observation_failed {
            scheduler.status.last_error = None;
        }
        scheduler.observation_failed = false;
        scheduler.status.pressure =
            watermark.is_some_and(|floor| spaces.iter().any(|s| s.free_blocks <= floor));
        if scheduler.pressure_sampler.after_collection {
            scheduler.status.pressure_hold = scheduler.status.pressure;
            scheduler.pressure_sampler.after_collection = false;
        } else if !scheduler.status.pressure || scheduler.status.space != spaces {
            scheduler.status.pressure_hold = false;
        }
        scheduler.status.space = spaces;
        scheduler.since_probe = 0;
        Ok(())
    }

    fn transaction_gc_tick(&mut self) {
        let Some(config) = self.transaction_gc_schedule.config else {
            return;
        };
        let active = self.transaction_state().durable_gc_phase() != "idle";
        if !active && !self.transaction_gc_schedule.status.requested {
            return;
        }
        // Clear-pressure observations are advisory and can include maintenance
        // churn. Keep their cursor so repeated GC ticks cannot starve a probe.
        if self.transaction_gc_schedule.status.pressure {
            self.transaction_gc_schedule.pressure_sampler.scan = None;
        }
        self.transaction_gc_schedule.running = true;
        let start = Instant::now();
        let result = self.collect_persistent_transaction_objects(config.gc);
        let elapsed = nanos(start);
        self.transaction_gc_schedule.running = false;
        let scheduler = &mut self.transaction_gc_schedule;
        scheduler.status.maintenance_calls = scheduler.status.maintenance_calls.saturating_add(1);
        scheduler.status.max_maintenance_nanos =
            scheduler.status.max_maintenance_nanos.max(elapsed);
        match result {
            Ok(report) => {
                scheduler.status.last_error = None;
                scheduler.status.requested = false;
                scheduler.status.retired_bytes = scheduler
                    .status
                    .retired_bytes
                    .saturating_add(report.control_retired_bytes);
                scheduler.status.metadata_bytes = scheduler
                    .status
                    .metadata_bytes
                    .saturating_add(report.durable_metadata_bytes);
                scheduler.status.copied_bytes = scheduler
                    .status
                    .copied_bytes
                    .saturating_add(report.copied_bytes);
                if report.complete {
                    scheduler.status.completed_cycles =
                        scheduler.status.completed_cycles.saturating_add(1);
                    scheduler.since_cycle = 0;
                }
                let reprobe = report.complete && scheduler.status.pressure;
                scheduler.status.last_report = Some(report);
                if reprobe {
                    self.transaction_gc_schedule.pressure_sampler.scan = None;
                    self.transaction_gc_schedule
                        .pressure_sampler
                        .after_collection = true;
                    if let Err(error) = self.transaction_gc_sample_space() {
                        self.transaction_gc_schedule.status.last_error = Some(format!("{error:#}"));
                        self.transaction_gc_schedule.observation_failed = true;
                    }
                }
            }
            Err(error) => {
                scheduler.status.requested = true;
                scheduler.status.last_error = Some(format!("{error:#}"));
            }
        }
    }

    /// Called after entering the external value scope, before invoking guest
    /// code. Nested/reentrant calls are deliberately left to their outer frame.
    pub(crate) fn transaction_gc_before_call(&mut self) -> Result<()> {
        if self.transaction_gc_schedule.config.is_none() {
            return Ok(());
        }
        if !self.transaction_gc_outer_boundary() {
            return Ok(());
        }
        self.transaction_gc_service_before()
    }

    /// Reopening may have pending exclusive GC before any Instance/Func exists.
    /// Refusal here precedes instance allocation or execution of its start.
    pub(crate) fn transaction_gc_before_instance(&mut self) -> Result<()> {
        if self.transaction_gc_schedule.config.is_none() {
            return Ok(());
        }
        if self.transaction_extern_scope_depth != 0
            || self.transaction_gc_schedule.running
            || unsafe { *self.vm_store_context().stack_limit.get() != usize::MAX }
            || !self.transaction_state().can_collect_volatile_objects()
        {
            return Ok(());
        }
        self.transaction_gc_service_before()
    }

    fn transaction_gc_service_before(&mut self) -> Result<()> {
        let Some(config) = self.transaction_gc_schedule.config else {
            return Ok(());
        };
        self.transaction_gc_schedule.since_probe =
            self.transaction_gc_schedule.since_probe.saturating_add(1);
        if config.free_block_watermark.is_some()
            && (self.transaction_gc_schedule.since_probe >= config.pressure_check_calls
                || self.transaction_gc_schedule.observation_failed
                || self.transaction_gc_schedule.pressure_sampler.pending())
        {
            if let Err(error) = self.transaction_gc_sample_space() {
                self.transaction_gc_schedule.status.last_error = Some(format!("{error:#}"));
                self.transaction_gc_schedule.observation_failed = true;
                return self.transaction_gc_defer("storage pressure observation failed");
            }
        }
        if self.transaction_gc_sampling_blocks_admission()
            || self.transaction_gc_schedule.observation_failed
        {
            return self
                .transaction_gc_defer("storage pressure observation needs another host boundary");
        }
        if self.transaction_gc_schedule.status.pressure_hold {
            return self.transaction_gc_defer("watermark remains unmet after collection; waiting for changed storage geometry, an explicit request, or reconfiguration");
        }
        if self.transaction_gc_schedule.status.pressure {
            self.transaction_gc_schedule.status.requested = true;
        }
        if !self.transaction_gc_admission_open()
            || self.transaction_gc_schedule.status.requested
            || self.transaction_gc_schedule.status.pressure
        {
            self.transaction_gc_tick();
        }
        if !self.transaction_gc_admission_open()
            || self.transaction_gc_schedule.status.pressure
            || self.transaction_gc_schedule.status.requested
            || self.transaction_gc_sampling_blocks_admission()
            || self.transaction_gc_schedule.observation_failed
        {
            return self.transaction_gc_defer(
                "maintenance needs another host boundary; inspect transaction_persistent_gc_status",
            );
        }
        Ok(())
    }

    fn transaction_gc_defer(&mut self, reason: &str) -> Result<()> {
        let status = &mut self.transaction_gc_schedule.status;
        status.deferred_calls = status.deferred_calls.saturating_add(1);
        Err(crate::Error::new(TransactionPersistentGcBackpressure {
            reason: reason.into(),
        }))
    }

    /// Results have already been converted into registered roots here. Never
    /// change the application's success/trap because of subsequent maintenance.
    pub(crate) fn transaction_gc_after_call(&mut self) {
        let Some(config) = self.transaction_gc_schedule.config else {
            return;
        };
        if !self.transaction_gc_outer_boundary() {
            return;
        }
        let scheduler = &mut self.transaction_gc_schedule;
        scheduler.status.application_calls = scheduler.status.application_calls.saturating_add(1);
        scheduler.since_cycle = scheduler.since_cycle.saturating_add(1);
        if config.interval_calls > 0 && scheduler.since_cycle >= config.interval_calls {
            scheduler.status.requested = true;
        }
        self.transaction_gc_tick();
    }
}

fn nanos(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(all(test, feature = "cranelift", feature = "wat", unix))]
mod tests;

#[cfg(all(test, feature = "cranelift", feature = "wat", unix))]
mod pressure_tests;
