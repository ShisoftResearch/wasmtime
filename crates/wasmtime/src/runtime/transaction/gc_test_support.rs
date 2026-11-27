//! Functional-test polling limits. These are not workload/measurement limits.
//! No collector call, Store borrow, native owner, retry or fallback lives here.
//!
//! Progress is bounded by a count of productive calls, which machine load does
//! not change. Time bounds only a stall: the wait since the last productive
//! call. Load slows every collector call, so a bound on total elapsed time
//! fails a correct, progressing cycle under a loaded full suite.
use super::TransactionPersistentGcReport;
use crate::prelude::*;
use std::time::{Duration, Instant};

/// Longest wait without a productive collector call, for waits that a loaded
/// host slows: a hang guard only (one direct in-place poll took 24 s under a
/// load of 180 on 112 cores). The productive-call limit bounds the work.
pub(crate) const GC_TEST_STALL_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug)]
pub(crate) struct GcTestPollBudget {
    context: String,
    productive_limit: u64,
    /// Longest wait without a productive call: a hang guard only.
    timeout: Duration,
    started: Instant,
    last_progress: Instant,
    calls: u64,
    productive_calls: u64,
    zero_slice_calls: u64,
    total_slices: u64,
    last_report: Option<TransactionPersistentGcReport>,
}

impl GcTestPollBudget {
    pub(crate) fn new(context: String, productive_limit: u64, timeout: Duration) -> Self {
        assert!(productive_limit > 0 && !timeout.is_zero());
        Self {
            context,
            productive_limit,
            timeout,
            started: Instant::now(),
            last_progress: Instant::now(),
            calls: 0,
            productive_calls: 0,
            zero_slice_calls: 0,
            total_slices: 0,
            last_report: None,
        }
    }

    /// Record every returned report before handling a terminal result. This
    /// never yields. Callers check admission on every incomplete report first.
    pub(crate) fn observe(&mut self, report: TransactionPersistentGcReport) -> Result<()> {
        self.calls = self
            .calls
            .checked_add(1)
            .context("GC poll count overflow")?;
        self.productive_calls = self
            .productive_calls
            .checked_add(u64::from(report.slices > 0))
            .context("GC productive poll count overflow")?;
        self.zero_slice_calls = self
            .zero_slice_calls
            .checked_add(u64::from(report.slices == 0))
            .context("GC zero-slice poll count overflow")?;
        self.total_slices = self
            .total_slices
            .checked_add(report.slices)
            .context("GC poll slice count overflow")?;
        if report.slices > 0 {
            self.last_progress = Instant::now();
        }
        self.last_report = Some(report);
        ensure!(
            self.productive_calls <= self.productive_limit,
            "GC productive-call limit exceeded: {self:?}, elapsed={:?}",
            self.started.elapsed()
        );
        self.check_deadline()
    }

    /// Only after the caller's admission and semantic assertions may an
    /// incomplete zero-slice report yield. Exhaustion fails before another GC
    /// call, while a terminal productive call exactly at the limit is valid.
    pub(crate) fn pending(&self) -> Result<()> {
        let report = self
            .last_report
            .as_ref()
            .context("GC poll report missing")?;
        ensure!(!report.complete, "completed GC report sent to pending wait");
        self.check_deadline()?;
        ensure!(
            self.productive_calls < self.productive_limit,
            "GC target not reached within productive-call limit: {self:?}, elapsed={:?}",
            self.started.elapsed()
        );
        if report.slices == 0 {
            std::thread::yield_now();
        }
        Ok(())
    }

    fn check_deadline(&self) -> Result<()> {
        ensure!(
            self.last_progress.elapsed() < self.timeout,
            "GC polling deadline exceeded without a productive call: {self:?}, elapsed={:?}",
            self.started.elapsed()
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(slices: u64, complete: bool) -> TransactionPersistentGcReport {
        TransactionPersistentGcReport {
            slices,
            complete,
            ..Default::default()
        }
    }

    #[test]
    fn productive_exhaustion_fails_before_another_call_and_keeps_last_report() {
        let mut budget = GcTestPollBudget::new("productive".into(), 1, Duration::from_secs(30));
        budget.observe(report(1, false)).unwrap();
        let error = budget.pending().unwrap_err();
        assert!(format!("{error:#}").contains("productive-call limit"));
        assert_eq!(budget.calls, 1);
        assert_eq!(budget.productive_calls, 1);
        assert_eq!(budget.last_report.as_ref().unwrap().slices, 1);
    }

    #[test]
    fn zero_slice_polls_do_not_spend_productive_limit_and_terminal_call_counts() {
        let mut budget = GcTestPollBudget::new("zero polls".into(), 1, Duration::from_secs(30));
        for _ in 0..3 {
            budget.observe(report(0, false)).unwrap();
            budget.pending().unwrap();
        }
        assert_eq!(budget.productive_calls, 0);
        assert_eq!(budget.zero_slice_calls, 3);
        budget.observe(report(1, true)).unwrap();
        assert_eq!(budget.calls, 4);
        assert_eq!(budget.productive_calls, 1);
        assert!(budget.last_report.as_ref().unwrap().complete);
    }

    #[test]
    fn terminal_report_cannot_bypass_productive_limit() {
        let mut budget = GcTestPollBudget::new("terminal".into(), 1, Duration::from_secs(30));
        budget.observe(report(1, false)).unwrap();
        assert!(budget.observe(report(1, true)).is_err());
        assert_eq!(budget.calls, 2);
        assert_eq!(budget.productive_calls, 2);
        assert!(budget.last_report.as_ref().unwrap().complete);
    }

    #[test]
    fn slow_productive_calls_do_not_spend_the_stall_deadline() {
        let mut budget = GcTestPollBudget::new("slow".into(), 3, Duration::from_secs(30));
        budget.started = Instant::now() - Duration::from_secs(300);
        budget.last_progress = budget.started;
        budget.observe(report(1, false)).unwrap();
        budget.pending().unwrap();
        budget.observe(report(0, false)).unwrap();
        budget.pending().unwrap();
        budget.observe(report(1, true)).unwrap();
        assert_eq!(budget.productive_calls, 2);
    }

    #[test]
    fn expired_zero_work_wait_fails_without_sleep_or_productive_calls() {
        let mut budget = GcTestPollBudget::new("deadline".into(), 1, Duration::from_secs(30));
        budget.observe(report(0, false)).unwrap();
        budget.last_progress = Instant::now() - Duration::from_secs(31);
        let error = budget.pending().unwrap_err();
        assert!(format!("{error:#}").contains("deadline exceeded"));
        assert_eq!(budget.productive_calls, 0);
        assert_eq!(budget.zero_slice_calls, 1);
        assert!(budget.observe(report(0, true)).is_err());
        assert!(budget.last_report.as_ref().unwrap().complete);
    }
}
