//! Measurement-only step profiler of the commit paths (logging cost model,
//! `docs/shisoft/2026-11-27-logging-cost-model.md`). Test builds only, and
//! off unless a profiling test calls [`enable`]: every hook is then one
//! relaxed load.
//!
//! A commit calls [`begin`] at its start and [`mark`] at each step boundary;
//! the time and the DAX persistence operations (`io_trace` counts) since the
//! previous boundary are charged to the step named by the mark. Marks in
//! nested calls charge the same per-thread clock, so a step never counts
//! twice. [`event`] counts discrete events (a fresh stream, a chunk
//! retirement) independently of steps.

use crate::runtime::vm::block_region::io_trace::{self, IoCounts};
use alloc::collections::BTreeMap;
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

static ENABLED: AtomicBool = AtomicBool::new(false);

/// One step's totals over every commit of this thread.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct StepStats {
    pub(crate) calls: u64,
    pub(crate) nanos: u64,
    pub(crate) io: IoCounts,
}

#[derive(Default)]
struct Probe {
    active: Option<(Instant, IoCounts)>,
    steps: BTreeMap<&'static str, StepStats>,
    events: BTreeMap<&'static str, u64>,
    commits: u64,
}

std::thread_local! {
    static PROBE: RefCell<Probe> = RefCell::new(Probe::default());
}

/// Turn the probe (and the `io_trace` counters it reads) on, process-wide.
pub(crate) fn enable() {
    io_trace::enable_counts();
    ENABLED.store(true, Ordering::Relaxed);
}

#[inline]
fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Start charging this thread's steps. A `begin` while active restarts the
/// clock and charges the gap to `"(unmarked)"`.
#[inline]
pub(crate) fn begin() {
    if !enabled() {
        return;
    }
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        if probe.active.is_some() {
            charge(&mut probe, "(unmarked)");
        }
        probe.commits += 1;
        probe.active = Some((Instant::now(), io_trace::counts()));
    });
}

fn charge(probe: &mut Probe, step: &'static str) {
    let Some((started, io)) = probe.active else {
        return;
    };
    let now = Instant::now();
    let counts = io_trace::counts();
    let entry = probe.steps.entry(step).or_default();
    entry.calls += 1;
    entry.nanos += u64::try_from(now.duration_since(started).as_nanos()).unwrap_or(u64::MAX);
    entry.io.add(counts.since(io));
    probe.active = Some((now, counts));
}

/// Charge everything since the previous boundary to `step`. A no-op unless
/// a commit of this thread is active.
#[inline]
pub(crate) fn mark(step: &'static str) {
    if !enabled() {
        return;
    }
    PROBE.with(|probe| charge(&mut probe.borrow_mut(), step));
}

/// [`mark`], then stop charging until the next [`begin`].
#[inline]
pub(crate) fn end(step: &'static str) {
    if !enabled() {
        return;
    }
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        charge(&mut probe, step);
        probe.active = None;
    });
}

/// Count one occurrence of `what` on this thread.
#[inline]
pub(crate) fn event(what: &'static str) {
    if !enabled() {
        return;
    }
    PROBE.with(|probe| *probe.borrow_mut().events.entry(what).or_default() += 1);
}

/// This thread's (commits begun, steps, events), then reset.
pub(crate) fn take() -> (
    u64,
    alloc::vec::Vec<(&'static str, StepStats)>,
    alloc::vec::Vec<(&'static str, u64)>,
) {
    PROBE.with(|probe| {
        let probe = core::mem::take(&mut *probe.borrow_mut());
        (
            probe.commits,
            probe.steps.into_iter().collect(),
            probe.events.into_iter().collect(),
        )
    })
}

/// One JSON object per step, for the profile tests' output.
pub(crate) fn json_steps(
    commits: u64,
    steps: &[(&'static str, StepStats)],
    events: &[(&'static str, u64)],
) -> alloc::string::String {
    use core::fmt::Write;
    let mut out = alloc::string::String::new();
    let _ = write!(out, "{{\"commits\":{commits},\"steps\":{{");
    for (index, (step, stats)) in steps.iter().enumerate() {
        let io = stats.io;
        let _ = write!(
            out,
            "{}\"{step}\":{{\"calls\":{},\"ns\":{},\"writes\":{},\"write_bytes\":{},\"atomics\":{},\"flush_ranges\":{},\"flush_lines\":{},\"fences\":{}}}",
            if index == 0 { "" } else { "," },
            stats.calls,
            stats.nanos,
            io.writes,
            io.write_bytes,
            io.atomic_words,
            io.flush_ranges,
            io.flush_lines,
            io.fences
        );
    }
    let _ = write!(out, "}},\"events\":{{");
    for (index, (what, count)) in events.iter().enumerate() {
        let _ = write!(out, "{}\"{what}\":{count}", if index == 0 { "" } else { "," });
    }
    out.push_str("}}");
    out
}

fn percentile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[rank.min(sorted.len() - 1)]
}

/// Commit latencies (ns) summarized as JSON.
pub(crate) fn latency_json(latencies: &mut [u64]) -> alloc::string::String {
    latencies.sort_unstable();
    let mean = latencies.iter().sum::<u64>() / (latencies.len().max(1) as u64);
    alloc::format!(
        "\"mean_ns\":{mean},\"p10_ns\":{},\"p50_ns\":{},\"p90_ns\":{},\"p99_ns\":{},\"max_ns\":{}",
        percentile(latencies, 0.10),
        percentile(latencies, 0.50),
        percentile(latencies, 0.90),
        percentile(latencies, 0.99),
        latencies.last().copied().unwrap_or(0)
    )
}

pub(crate) fn build_label() -> alloc::string::String {
    alloc::format!(
        "\"scheme\":\"{}\",\"addressing\":\"{}\",\"visibility\":\"{}\"",
        <super::logging::SelectedLoggingScheme as super::logging::LoggingScheme>::NAME,
        if super::addressing::SELECTED_IS_OFFSET { "offset" } else { "table" },
        if <super::visibility::SelectedVisibility as super::visibility::Visibility>::MULTIVERSION { "mvcc" } else { "sv" }
    )
}

