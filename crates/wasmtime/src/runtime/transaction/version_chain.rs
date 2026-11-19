pub(crate) use super::commit_record::{CommitRecord, CommitState};
use super::visibility::CommitTimestamp;
use crate::prelude::*;
use alloc::collections::VecDeque;
use alloc::sync::Arc;

/// A value together with the transaction that made it visible.
#[derive(Clone, Debug)]
pub(crate) struct Version<T> {
    pub(crate) commit: Arc<CommitRecord>,
    pub(crate) value: T,
}

/// Versions of one value, ordered from newest to oldest.
#[derive(Clone, Debug, Default)]
pub(crate) struct VersionChain<T> {
    versions: VecDeque<Version<T>>,
}

impl<T> VersionChain<T> {
    pub(crate) fn new_baseline(commit: Arc<CommitRecord>, value: T) -> Result<Self> {
        if !matches!(commit.state(), CommitState::Committed(_)) {
            bail!("baseline version requires a committed commit record");
        }

        let mut chain = Self::new_pending();
        chain.push_newest(commit, value);
        Ok(chain)
    }

    pub(crate) fn new_pending() -> Self {
        Self {
            versions: VecDeque::new(),
        }
    }

    pub(crate) fn push_newest(&mut self, commit: Arc<CommitRecord>, value: T) {
        self.versions.push_front(Version { commit, value });
    }

    pub(crate) fn read_visible(&self, snapshot: CommitTimestamp) -> Option<&T> {
        self.versions
            .iter()
            .find_map(|version| match version.commit.state() {
                CommitState::Committed(timestamp) if timestamp <= snapshot => Some(&version.value),
                CommitState::Pending | CommitState::Aborted | CommitState::Committed(_) => None,
            })
    }

    /// `read_visible` with the timestamp of the visible version.
    #[cfg_attr(
        not(all(feature = "transaction-logging-undo", feature = "transaction-mvcc")),
        allow(dead_code, reason = "Undo + MVCC compares it with the home version store")
    )]
    pub(crate) fn read_visible_stamped(
        &self,
        snapshot: CommitTimestamp,
    ) -> Option<(CommitTimestamp, &T)> {
        self.versions
            .iter()
            .find_map(|version| match version.commit.state() {
                CommitState::Committed(timestamp) if timestamp <= snapshot => {
                    Some((timestamp, &version.value))
                }
                CommitState::Pending | CommitState::Aborted | CommitState::Committed(_) => None,
            })
    }

    pub(crate) fn newest_committed_timestamp(&self) -> Option<CommitTimestamp> {
        self.versions
            .iter()
            .find_map(|version| match version.commit.state() {
                CommitState::Committed(timestamp) => Some(timestamp),
                CommitState::Pending | CommitState::Aborted => None,
            })
    }

    pub(crate) fn committed_predecessor(&self) -> Option<&T> {
        self.versions
            .iter()
            .find_map(|version| match version.commit.state() {
                CommitState::Committed(_) => Some(&version.value),
                CommitState::Pending | CommitState::Aborted => None,
            })
    }

    pub(crate) fn newest_committed_value(&self) -> Option<&T> {
        self.committed_predecessor()
    }

    pub(crate) fn has_pending_version(&self) -> bool {
        self.versions
            .iter()
            .any(|version| matches!(version.commit.state(), CommitState::Pending))
    }

    pub(crate) fn remove_newest_for_commit(&mut self, commit: &Arc<CommitRecord>) -> bool {
        if self
            .versions
            .front()
            .is_some_and(|version| Arc::ptr_eq(&version.commit, commit))
        {
            self.versions.pop_front();
            true
        } else {
            false
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.versions.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn newest_commit_record(&self) -> Option<&Arc<CommitRecord>> {
        self.versions.front().map(|version| &version.commit)
    }

    #[cfg(test)]
    pub(crate) fn version_count(&self) -> usize {
        self.versions.len()
    }

    pub(crate) fn prune_for_horizon(&mut self, horizon: CommitTimestamp) -> usize {
        let before = self.versions.len();
        let mut retained_predecessor = false;
        self.versions
            .retain(|version| match version.commit.state() {
                CommitState::Aborted | CommitState::Pending => true,
                CommitState::Committed(timestamp) => {
                    if timestamp > horizon {
                        true
                    } else if !retained_predecessor {
                        retained_predecessor = true;
                        true
                    } else {
                        false
                    }
                }
            });
        before - self.versions.len()
    }

    #[cfg(test)]
    fn committed_timestamps(&self) -> Vec<CommitTimestamp> {
        self.versions
            .iter()
            .filter_map(|version| match version.commit.state() {
                CommitState::Committed(timestamp) => Some(timestamp),
                CommitState::Pending | CommitState::Aborted => None,
            })
            .collect()
    }
}

/// Accessors for the in-place home version store, which needs positions and
/// in-place edits that the MVCC callers do not.
#[cfg(any(
    feature = "transaction-logging-undo",
    feature = "transaction-logging-redo"
))]
impl<T> VersionChain<T> {
    /// Versions from newest to oldest.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &Version<T>> {
        self.versions.iter()
    }

    /// Versions from newest to oldest, for in-place edits of the value.
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut Version<T>> {
        self.versions.iter_mut()
    }

    pub(crate) fn len(&self) -> usize {
        self.versions.len()
    }

    /// Keeps the versions for which `keep` is true. It visits them from newest
    /// to oldest, once each.
    pub(crate) fn retain(&mut self, keep: impl FnMut(&Version<T>) -> bool) {
        let mut keep = keep;
        self.versions.retain(|version| keep(version));
    }
}

#[cfg(all(test, feature = "transaction-mvcc"))]
mod tests {
    use super::*;
    use alloc::sync::Arc;

    #[test]
    fn pending_and_aborted_versions_are_invisible() {
        let baseline = Arc::new(CommitRecord::committed_for_baseline(0).unwrap());
        let pending = Arc::new(CommitRecord::pending());
        let aborted = Arc::new(CommitRecord::pending());
        let mut chain = VersionChain::new_baseline(baseline, 10_u64).unwrap();
        chain.push_newest(pending, 20);
        chain.push_newest(aborted.clone(), 30);
        aborted.abort().unwrap();

        assert_eq!(chain.read_visible(100), Some(&10));
    }

    #[test]
    fn baseline_requires_a_committed_record() {
        let pending = Arc::new(CommitRecord::pending());
        let aborted = Arc::new(CommitRecord::pending());
        aborted.abort().unwrap();

        assert!(VersionChain::new_baseline(pending, 1_u64).is_err());
        assert!(VersionChain::new_baseline(aborted, 2_u64).is_err());
    }

    #[test]
    fn one_commit_record_exposes_multiple_chains_atomically() {
        let baseline = Arc::new(CommitRecord::committed_for_baseline(0).unwrap());
        let commit = Arc::new(CommitRecord::pending());
        let mut left = VersionChain::new_baseline(baseline.clone(), 1_u64).unwrap();
        let mut right = VersionChain::new_baseline(baseline, 2_u64).unwrap();
        left.push_newest(commit.clone(), 11);
        right.push_newest(commit.clone(), 22);

        assert_eq!(left.read_visible(1), Some(&1));
        assert_eq!(right.read_visible(1), Some(&2));
        commit.commit(1).unwrap();
        assert_eq!(left.read_visible(1), Some(&11));
        assert_eq!(right.read_visible(1), Some(&22));
    }

    #[test]
    fn horizon_pruning_keeps_one_predecessor_and_all_newer_commits() {
        let mut chain = VersionChain::new_baseline(
            Arc::new(CommitRecord::committed_for_baseline(0).unwrap()),
            0_u64,
        )
        .unwrap();
        for timestamp in 1..=5 {
            chain.push_newest(
                Arc::new(CommitRecord::committed_for_baseline(timestamp).unwrap()),
                timestamp,
            );
        }

        chain.prune_for_horizon(3);
        assert_eq!(chain.committed_timestamps(), vec![5, 4, 3]);
        assert_eq!(chain.read_visible(3), Some(&3));
    }

    #[test]
    fn pruning_retains_pending_and_aborted_versions() {
        let mut chain = VersionChain::new_pending();
        let pending = Arc::new(CommitRecord::pending());
        let aborted = Arc::new(CommitRecord::pending());
        chain.push_newest(pending, 1_u64);
        chain.push_newest(aborted.clone(), 2_u64);
        aborted.abort().unwrap();

        chain.prune_for_horizon(0);
        assert_eq!(chain.read_visible(100), None);
        assert_eq!(chain.versions.len(), 2);
        assert!(
            chain
                .versions
                .iter()
                .any(|version| version.commit.state() == CommitState::Aborted)
        );
    }

    #[test]
    fn committed_accessors_skip_pending_and_aborted_versions() {
        let baseline = Arc::new(CommitRecord::committed_for_baseline(1).unwrap());
        let pending = Arc::new(CommitRecord::pending());
        let aborted = Arc::new(CommitRecord::pending());
        let mut chain = VersionChain::new_baseline(baseline, 10_u64).unwrap();
        chain.push_newest(aborted.clone(), 20);
        chain.push_newest(pending.clone(), 30);
        aborted.abort().unwrap();

        assert_eq!(chain.newest_committed_timestamp(), Some(1));
        assert_eq!(chain.committed_predecessor(), Some(&10));
        pending.commit(2).unwrap();
        assert_eq!(chain.newest_committed_timestamp(), Some(2));
        assert_eq!(chain.committed_predecessor(), Some(&30));
    }

    #[test]
    fn pruning_without_snapshots_keeps_the_newest_committed_version() {
        let mut chain = VersionChain::new_baseline(
            Arc::new(CommitRecord::committed_for_baseline(0).unwrap()),
            0_u64,
        )
        .unwrap();
        for timestamp in 1..=2 {
            chain.push_newest(
                Arc::new(CommitRecord::committed_for_baseline(timestamp).unwrap()),
                timestamp,
            );
        }

        chain.prune_for_horizon(2);
        assert_eq!(chain.committed_timestamps(), vec![2]);
        assert_eq!(chain.read_visible(2), Some(&2));
    }
}
