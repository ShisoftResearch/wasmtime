use super::visibility::{BASELINE_TIMESTAMP, CommitTimestamp};
use crate::prelude::*;
use core::sync::atomic::{AtomicU64, Ordering};

const PENDING_STATE: u64 = 0;
const ABORTED_STATE: u64 = u64::MAX;

/// The outcome of a transaction's commit attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CommitState {
    Pending,
    Committed(CommitTimestamp),
    Aborted,
}

/// A commit outcome shared by every version written by one transaction.
#[derive(Debug)]
pub(crate) struct CommitRecord {
    state: AtomicU64,
    is_baseline: bool,
}

impl CommitRecord {
    pub(crate) fn pending() -> Self {
        Self {
            state: AtomicU64::new(PENDING_STATE),
            is_baseline: false,
        }
    }

    pub(crate) fn committed_for_baseline(timestamp: CommitTimestamp) -> Result<Self> {
        if timestamp == ABORTED_STATE {
            bail!("commit timestamp must not be u64::MAX");
        }

        Ok(Self {
            state: AtomicU64::new(timestamp),
            is_baseline: timestamp == BASELINE_TIMESTAMP,
        })
    }

    pub(crate) fn state(&self) -> CommitState {
        match self.state.load(Ordering::Acquire) {
            PENDING_STATE if self.is_baseline => CommitState::Committed(BASELINE_TIMESTAMP),
            PENDING_STATE => CommitState::Pending,
            ABORTED_STATE => CommitState::Aborted,
            timestamp => CommitState::Committed(timestamp),
        }
    }

    pub(crate) fn commit(&self, timestamp: CommitTimestamp) -> Result<()> {
        if !matches!(self.state(), CommitState::Pending) {
            bail!("commit record is no longer pending");
        }
        if timestamp == PENDING_STATE || timestamp == ABORTED_STATE {
            bail!("commit timestamp must be in 1..u64::MAX");
        }

        self.state
            .compare_exchange(
                PENDING_STATE,
                timestamp,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .map(|_| ())
            .map_err(|_| crate::format_err!("commit record is no longer pending"))
    }

    pub(crate) fn abort(&self) -> Result<()> {
        if !matches!(self.state(), CommitState::Pending) {
            bail!("commit record is no longer pending");
        }

        self.state
            .compare_exchange(
                PENDING_STATE,
                ABORTED_STATE,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .map(|_| ())
            .map_err(|_| crate::format_err!("commit record is no longer pending"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_records_allow_only_one_valid_terminal_transition() {
        let record = CommitRecord::pending();

        assert_eq!(record.state(), CommitState::Pending);
        assert!(record.commit(0).is_err());
        assert!(record.commit(u64::MAX).is_err());
        record.commit(7).unwrap();
        assert_eq!(record.state(), CommitState::Committed(7));
        assert!(
            record
                .commit(0)
                .unwrap_err()
                .to_string()
                .contains("commit record is no longer pending")
        );
        assert!(
            record
                .abort()
                .unwrap_err()
                .to_string()
                .contains("commit record is no longer pending")
        );
    }
}
