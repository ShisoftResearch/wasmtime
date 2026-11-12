//! Shared outcomes for physical offset-version members, never an address index.
//!
//! Payloads and predecessor words stay in storage. Live reads address those
//! records directly; this registry only answers whether an authenticated member
//! belongs to a pending, aborted, or committed publication, plus one bounded
//! certification timestamp/outcome per object. MVCC uses the same
//! CommitRecord as the other domains written by that transaction.

use super::ObjectId;
use super::commit_record::{CommitRecord, CommitState};
use crate::prelude::*;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use alloc::vec::Vec;
use std::sync::{Mutex, MutexGuard};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct DirectPublicationKey {
    pub(crate) stream: u32,
    pub(crate) transaction: u32,
}

impl DirectPublicationKey {
    pub(crate) fn as_raw(self) -> u64 {
        (u64::from(self.stream) << 32) | u64::from(self.transaction)
    }

    pub(crate) fn from_raw(raw: u64) -> Self {
        Self {
            stream: (raw >> 32) as u32,
            transaction: raw as u32,
        }
    }
}

#[derive(Debug)]
struct Publication {
    outcome: Arc<CommitRecord>,
    members: BTreeSet<u64>,
}

/// Certification metadata only. No payload, physical address, or history is
/// retained here. A pending/aborted outcome cannot erase an earlier commit.
#[derive(Debug)]
struct ObjectState {
    previous_committed_ts: u64,
    latest_outcome: Arc<CommitRecord>,
}
impl ObjectState {
    fn committed_timestamp(&self) -> u64 {
        match self.latest_outcome.state() {
            CommitState::Committed(timestamp) => self.previous_committed_ts.max(timestamp),
            CommitState::Pending | CommitState::Aborted => self.previous_committed_ts,
        }
    }
}

#[derive(Debug, Default)]
struct ChainState {
    publications: BTreeMap<DirectPublicationKey, Publication>,
    objects: BTreeMap<ObjectId, ObjectState>,
    timestamp_floor: u64,
}

/// Complete, isolated registry replacement. Construction performs every
/// allocation and validates recovery outcomes before touching a live registry.
#[derive(Debug)]
pub(crate) struct PreparedDirectChainState(ChainState);
impl PreparedDirectChainState {
    pub(crate) fn timestamp_floor(&self) -> u64 {
        self.0.timestamp_floor
    }
}

/// Acquired before any shared recovery metadata moves. Installation is a pure
/// swap; retain the displaced state until this and all outer locks are released.
pub(crate) struct DirectChainInstallGuard<'a>(MutexGuard<'a, ChainState>);
impl DirectChainInstallGuard<'_> {
    pub(crate) fn timestamp_floor(&self) -> u64 {
        self.0.timestamp_floor
    }
    pub(crate) fn install(
        &mut self,
        mut prepared: PreparedDirectChainState,
    ) -> PreparedDirectChainState {
        prepared.0.timestamp_floor = prepared.0.timestamp_floor.max(self.0.timestamp_floor);
        core::mem::swap(&mut *self.0, &mut prepared.0);
        prepared
    }
    /// Validated recovery starts a fresh quiescent epoch at the reconstructed
    /// floor, which may be lower than this process's previous clock. The outer
    /// installer must replace RAM histories and clocks in the same locked swap.
    pub(crate) fn install_recovered(
        &mut self,
        mut prepared: PreparedDirectChainState,
    ) -> PreparedDirectChainState {
        core::mem::swap(&mut *self.0, &mut prepared.0);
        prepared
    }
}

#[derive(Debug, Default)]
pub(crate) struct DirectChain {
    state: Mutex<ChainState>,
}

impl DirectChain {
    /// Called only after binding a publication to its actual storage owner.
    /// A transaction key alone is not a proof that any record committed.
    pub(crate) fn register(
        &self,
        key: DirectPublicationKey,
        outcome: Arc<CommitRecord>,
        members: impl IntoIterator<Item = u64>,
    ) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| crate::format_err!("direct-chain outcome lock is poisoned"))?;
        let publication = state
            .publications
            .entry(key)
            .or_insert_with(|| Publication {
                outcome: outcome.clone(),
                members: BTreeSet::new(),
            });
        ensure!(
            Arc::ptr_eq(&publication.outcome, &outcome),
            "direct publication key already belongs to another outcome"
        );
        for raw in members {
            ensure!(
                matches!(
                    super::direct_address::DirectRef::decode_durable(raw)?,
                    super::direct_address::DirectRef::Persistent(_)
                ),
                "direct publication member is not a physical reference"
            );
            publication.members.insert(raw);
        }
        Ok(())
    }

    /// Register authenticated members and bounded per-object certification
    /// metadata under the publication gate. Object IDs never resolve addresses.
    pub(crate) fn register_object_members(
        &self,
        key: DirectPublicationKey,
        outcome: Arc<CommitRecord>,
        members: impl IntoIterator<Item = (ObjectId, u64)>,
    ) -> Result<()> {
        let members = members.into_iter().collect::<Vec<_>>();
        let mut physical = BTreeMap::new();
        for &(object, raw) in &members {
            ensure!(
                object.object_index < (1u64 << 60),
                "direct object exceeds namespace"
            );
            ensure!(
                matches!(
                    super::direct_address::DirectRef::decode_durable(raw)?,
                    super::direct_address::DirectRef::Persistent(_)
                ),
                "direct publication member is not a physical reference"
            );
            if let Some(previous) = physical.insert(raw, object) {
                ensure!(
                    previous == object,
                    "direct physical member has conflicting object identities"
                );
            }
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| crate::format_err!("direct-chain outcome lock is poisoned"))?;
        if let Some(existing) = state.publications.get(&key) {
            ensure!(
                Arc::ptr_eq(&existing.outcome, &outcome),
                "direct publication key already belongs to another outcome"
            );
        }
        let publication = state
            .publications
            .entry(key)
            .or_insert_with(|| Publication {
                outcome: outcome.clone(),
                members: BTreeSet::new(),
            });
        publication
            .members
            .extend(members.iter().map(|&(_, raw)| raw));
        for (object, _) in members {
            state
                .objects
                .entry(object)
                .and_modify(|current| {
                    // Capture the previous Arc's committed outcome before replacing
                    // it. Unordered recovered commits also merge through this max.
                    current.previous_committed_ts = current.committed_timestamp();
                    current.latest_outcome = outcome.clone();
                })
                .or_insert_with(|| ObjectState {
                    previous_committed_ts: 0,
                    latest_outcome: outcome.clone(),
                });
        }
        Ok(())
    }

    pub(crate) fn latest_object_timestamp(&self, object: ObjectId) -> Result<Option<u64>> {
        let state = self
            .state
            .lock()
            .map_err(|_| crate::format_err!("direct-chain outcome lock is poisoned"))?;
        Ok(state
            .objects
            .get(&object)
            .map(ObjectState::committed_timestamp))
    }

    pub(crate) fn prepare_recovered_state(
        timestamp_floor: u64,
        publications: impl IntoIterator<
            Item = (
                DirectPublicationKey,
                Arc<CommitRecord>,
                Vec<(ObjectId, u64)>,
            ),
        >,
    ) -> Result<PreparedDirectChainState> {
        ensure!(
            timestamp_floor < u64::MAX,
            "invalid recovered direct-chain timestamp floor"
        );
        let staged = Self::default();
        let mut keys = BTreeSet::new();
        let mut physical_members = BTreeSet::new();
        for (key, outcome, members) in publications {
            ensure!(
                keys.insert(key),
                "duplicate recovered direct publication key"
            );
            ensure!(
                !members.is_empty(),
                "recovered direct publication has no members"
            );
            match outcome.state() {
                CommitState::Committed(timestamp) => ensure!(
                    timestamp > 0 && timestamp <= timestamp_floor,
                    "recovered direct outcome exceeds timestamp floor"
                ),
                CommitState::Aborted => {}
                CommitState::Pending => bail!("recovered direct outcome is still pending"),
            }
            for &(_, raw) in &members {
                ensure!(
                    physical_members.insert(raw),
                    "duplicate recovered direct physical member"
                );
            }
            staged.register_object_members(key, outcome, members)?;
        }
        staged.observe_timestamp(timestamp_floor)?;
        staged.take_prepared_state()
    }

    /// Online checkpoint replacement removes covered old physical members,
    /// while retaining exact registrations whose publication lies outside the
    /// selected cut. The predicate classifies existing authority only; it never
    /// grants commitment or admits another body with the same key.
    pub(crate) fn preserve_uncovered_checkpoint_members(
        &self,
        mut prepared: PreparedDirectChainState,
        mut covered: impl FnMut(DirectPublicationKey) -> Result<bool>,
    ) -> Result<PreparedDirectChainState> {
        let state = self
            .state
            .lock()
            .map_err(|_| crate::format_err!("direct-chain outcome lock is poisoned"))?;
        let mut retained_outcomes = BTreeSet::new();
        let mut physical = BTreeMap::new();
        for (&key, publication) in &prepared.0.publications {
            for &raw in &publication.members {
                physical.insert(raw, key);
            }
        }
        for (&key, publication) in &state.publications {
            if covered(key)? {
                ensure!(
                    publication.outcome.state() != CommitState::Pending,
                    "checkpoint covers a pending publication owner"
                );
                continue;
            }
            retained_outcomes.insert(Arc::as_ptr(&publication.outcome));
            for &raw in &publication.members {
                ensure!(
                    physical
                        .insert(raw, key)
                        .is_none_or(|previous| previous == key),
                    "uncovered member conflicts with selected publication membership"
                );
            }
            let replacement = prepared
                .0
                .publications
                .entry(key)
                .or_insert_with(|| Publication {
                    outcome: publication.outcome.clone(),
                    members: BTreeSet::new(),
                });
            ensure!(
                Arc::ptr_eq(&replacement.outcome, &publication.outcome),
                "checkpoint changes an uncovered shared outcome"
            );
            replacement
                .members
                .extend(publication.members.iter().copied());
        }
        // One bounded scalar/outcome per retained identity. Keep the existing
        // latest Arc for an uncovered transaction, including pending/aborted
        // outcomes, and merge the committed maximum with selected metadata.
        // No physical-member-to-object history or address lookup is introduced.
        for (&object, previous) in &state.objects {
            if let Some(replacement) = prepared.0.objects.get_mut(&object) {
                let committed = replacement
                    .committed_timestamp()
                    .max(previous.committed_timestamp());
                replacement.previous_committed_ts = committed;
                if retained_outcomes.contains(&Arc::as_ptr(&previous.latest_outcome)) {
                    replacement.latest_outcome = previous.latest_outcome.clone();
                }
            } else if retained_outcomes.contains(&Arc::as_ptr(&previous.latest_outcome)) {
                prepared.0.objects.insert(
                    object,
                    ObjectState {
                        previous_committed_ts: previous.committed_timestamp(),
                        latest_outcome: previous.latest_outcome.clone(),
                    },
                );
            }
        }
        prepared.0.timestamp_floor = prepared.0.timestamp_floor.max(state.timestamp_floor);
        Ok(prepared)
    }

    /// Drain ONLY an isolated recovery staging registry. The live replacement
    /// is installed later under the owner's complete recovery lock set.
    pub(crate) fn take_prepared_state(&self) -> Result<PreparedDirectChainState> {
        let mut guard = self.lock_recovered_install()?;
        Ok(PreparedDirectChainState(core::mem::take(&mut *guard.0)))
    }

    pub(crate) fn lock_recovered_install(&self) -> Result<DirectChainInstallGuard<'_>> {
        Ok(DirectChainInstallGuard(self.state.lock().map_err(
            |_| crate::format_err!("direct-chain outcome lock is poisoned"),
        )?))
    }

    /// The caller has pinned and validated the physical record and its key.
    /// Checking exact membership prevents a plausible header/key from becoming
    /// publication authority for unrelated bytes at another offset.
    pub(crate) fn outcome(&self, key: DirectPublicationKey, raw: u64) -> Result<CommitState> {
        let state = self
            .state
            .lock()
            .map_err(|_| crate::format_err!("direct-chain outcome lock is poisoned"))?;
        let publication = state
            .publications
            .get(&key)
            .context("direct version has no registered publication outcome")?;
        ensure!(
            publication.members.contains(&raw),
            "direct version is not a validated publication member"
        );
        Ok(publication.outcome.state())
    }

    /// Decision reuse only: callers must supply independent authenticated
    /// physical membership (e.g. the selected ChainMember checkpoint). A key
    /// alone is never permission to admit or resolve an object address.
    pub(crate) fn publication_outcome(
        &self,
        key: DirectPublicationKey,
    ) -> Result<Option<Arc<CommitRecord>>> {
        let state = self
            .state
            .lock()
            .map_err(|_| crate::format_err!("direct-chain outcome lock is poisoned"))?;
        Ok(state.publications.get(&key).map(|p| p.outcome.clone()))
    }

    pub(crate) fn timestamp_floor(&self) -> Result<u64> {
        Ok(self
            .state
            .lock()
            .map_err(|_| crate::format_err!("direct-chain outcome lock is poisoned"))?
            .timestamp_floor)
    }

    /// Publication admission serializes reservation in single-version builds.
    /// MVCC reserves through its coordinator instead and observes that same
    /// timestamp here after the shared outcome has committed.
    pub(crate) fn next_timestamp(&self) -> Result<u64> {
        self.timestamp_floor()?
            .checked_add(1)
            .filter(|timestamp| *timestamp < u64::MAX)
            .context("direct-chain timestamp exhausted")
    }

    pub(crate) fn observe_timestamp(&self, timestamp: u64) -> Result<()> {
        ensure!(timestamp < u64::MAX, "invalid direct-chain timestamp");
        let mut state = self
            .state
            .lock()
            .map_err(|_| crate::format_err!("direct-chain outcome lock is poisoned"))?;
        state.timestamp_floor = state.timestamp_floor.max(timestamp);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::transaction::direct_address::PersistentDirectRef;

    #[test]
    fn physical_members_share_one_transaction_outcome() -> Result<()> {
        let chain = DirectChain::default();
        let key = DirectPublicationKey {
            stream: 7,
            transaction: 3,
        };
        let a = PersistentDirectRef::new(4096, 1)?.as_raw();
        let b = PersistentDirectRef::new(8192, 1)?.as_raw();
        let outcome = Arc::new(CommitRecord::pending());
        chain.register(key, outcome.clone(), [a, b])?;
        assert_eq!(chain.outcome(key, a)?, CommitState::Pending);
        outcome.commit(9)?;
        assert_eq!(chain.outcome(key, a)?, CommitState::Committed(9));
        assert_eq!(chain.outcome(key, b)?, CommitState::Committed(9));
        assert!(
            chain
                .outcome(key, PersistentDirectRef::new(12288, 1)?.as_raw())
                .is_err()
        );
        assert!(
            chain
                .register(key, Arc::new(CommitRecord::pending()), [a])
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn aborted_members_remain_routable_without_visible_payloads() -> Result<()> {
        let chain = DirectChain::default();
        let key = DirectPublicationKey {
            stream: 9,
            transaction: 4,
        };
        let raw = PersistentDirectRef::new(4096, 2)?.as_raw();
        let outcome = Arc::new(CommitRecord::pending());
        chain.register(key, outcome.clone(), [raw])?;
        outcome.abort()?;
        assert_eq!(chain.outcome(key, raw)?, CommitState::Aborted);
        assert_eq!(chain.timestamp_floor()?, 0);
        Ok(())
    }

    #[test]
    fn timestamp_floor_is_monotone_and_rejects_overflow() -> Result<()> {
        let chain = DirectChain::default();
        assert_eq!(chain.next_timestamp()?, 1);
        chain.observe_timestamp(30)?;
        chain.observe_timestamp(10)?;
        assert_eq!(chain.next_timestamp()?, 31);
        assert!(chain.observe_timestamp(u64::MAX).is_err());
        chain.observe_timestamp(u64::MAX - 1)?;
        assert!(chain.next_timestamp().is_err());
        Ok(())
    }

    #[test]
    fn recovered_epoch_rebases_exact_floor_and_replaces_physical_membership() -> Result<()> {
        let chain = DirectChain::default();
        let key = DirectPublicationKey {
            stream: 7,
            transaction: 1,
        };
        let object = ObjectId { object_index: 3 };
        let old_raw = PersistentDirectRef::new(4096, 1)?.as_raw();
        let new_raw = PersistentDirectRef::new(8192, 1)?.as_raw();
        let outcome = Arc::new(CommitRecord::pending());
        outcome.commit(3)?;
        chain.register_object_members(key, outcome.clone(), [(object, old_raw)])?;
        chain.observe_timestamp(99)?;
        let prepared =
            DirectChain::prepare_recovered_state(3, [(key, outcome, vec![(object, new_raw)])])?;
        let mut guard = chain.lock_recovered_install()?;
        let displaced = guard.install_recovered(prepared);
        drop(guard);
        drop(displaced);
        assert_eq!(chain.timestamp_floor()?, 3);
        assert_eq!(chain.next_timestamp()?, 4);
        assert!(chain.outcome(key, old_raw).is_err());
        assert_eq!(chain.outcome(key, new_raw)?, CommitState::Committed(3));
        assert_eq!(chain.latest_object_timestamp(object)?, Some(3));
        Ok(())
    }

    #[test]
    fn pending_and_aborted_object_outcomes_preserve_prior_committed_timestamp() -> Result<()> {
        let chain = DirectChain::default();
        let object = ObjectId { object_index: 7 };
        let raw = PersistentDirectRef::new(4096, 1)?.as_raw();
        let key = |transaction| DirectPublicationKey {
            stream: 7,
            transaction,
        };
        let committed = Arc::new(CommitRecord::pending());
        committed.commit(9)?;
        chain.register_object_members(key(1), committed, [(object, raw)])?;
        let pending = Arc::new(CommitRecord::pending());
        chain.register_object_members(key(2), pending.clone(), [(object, raw + 4)])?;
        assert_eq!(chain.latest_object_timestamp(object)?, Some(9));
        pending.abort()?;
        assert_eq!(chain.latest_object_timestamp(object)?, Some(9));
        let next = Arc::new(CommitRecord::pending());
        chain.register_object_members(key(3), next.clone(), [(object, raw + 8)])?;
        next.commit(14)?;
        assert_eq!(chain.latest_object_timestamp(object)?, Some(14));
        assert_eq!(
            chain.latest_object_timestamp(ObjectId { object_index: 8 })?,
            None
        );
        Ok(())
    }

    #[test]
    fn checkpoint_replaces_covered_members_and_preserves_uncovered_outcomes_and_scalars()
    -> Result<()> {
        let chain = DirectChain::default();
        let object = ObjectId { object_index: 3 };
        let suffix_only = ObjectId { object_index: 4 };
        let dead = ObjectId { object_index: 5 };
        let key = |transaction| DirectPublicationKey {
            stream: 7,
            transaction,
        };
        let raw = |block: u64| PersistentDirectRef::new(block * 4096, 1).map(|r| r.as_raw());
        let committed = |timestamp| -> Result<Arc<CommitRecord>> {
            let outcome = Arc::new(CommitRecord::pending());
            outcome.commit(timestamp)?;
            Ok(outcome)
        };
        let covered = committed(3)?;
        chain.register_object_members(key(1), covered.clone(), [(object, raw(1)?)])?;
        chain.register_object_members(key(2), committed(4)?, [(dead, raw(2)?)])?;
        let suffix = committed(8)?;
        chain.register_object_members(key(3), suffix.clone(), [(object, raw(3)?)])?;
        let aborted = Arc::new(CommitRecord::pending());
        aborted.abort()?;
        chain.register_object_members(key(4), aborted.clone(), [(object, raw(4)?)])?;
        let pending = Arc::new(CommitRecord::pending());
        chain.register_object_members(
            key(5),
            pending.clone(),
            [(object, raw(5)?), (suffix_only, raw(6)?)],
        )?;
        chain.observe_timestamp(12)?;
        let prepared =
            DirectChain::prepare_recovered_state(3, [(key(1), covered, vec![(object, raw(10)?)])])?;
        let prepared = chain
            .preserve_uncovered_checkpoint_members(prepared, |key| Ok(key.transaction <= 2))?;
        let displaced = chain.lock_recovered_install()?.install(prepared);
        drop(displaced);
        assert!(chain.outcome(key(1), raw(1)?).is_err());
        assert!(chain.outcome(key(2), raw(2)?).is_err());
        assert_eq!(chain.outcome(key(1), raw(10)?)?, CommitState::Committed(3));
        assert!(Arc::ptr_eq(
            &chain.publication_outcome(key(3))?.unwrap(),
            &suffix
        ));
        assert!(Arc::ptr_eq(
            &chain.publication_outcome(key(4))?.unwrap(),
            &aborted
        ));
        assert!(Arc::ptr_eq(
            &chain.publication_outcome(key(5))?.unwrap(),
            &pending
        ));
        assert_eq!(chain.outcome(key(3), raw(3)?)?, CommitState::Committed(8));
        assert_eq!(chain.outcome(key(4), raw(4)?)?, CommitState::Aborted);
        assert_eq!(chain.outcome(key(5), raw(6)?)?, CommitState::Pending);
        assert_eq!(chain.latest_object_timestamp(object)?, Some(8));
        assert_eq!(chain.latest_object_timestamp(dead)?, None);
        assert_eq!(chain.timestamp_floor()?, 12);
        pending.commit(13)?;
        assert_eq!(chain.latest_object_timestamp(object)?, Some(13));
        assert_eq!(chain.latest_object_timestamp(suffix_only)?, Some(13));
        Ok(())
    }

    #[test]
    fn checkpoint_conflict_fails_before_changing_live_registry() -> Result<()> {
        let chain = DirectChain::default();
        let object = ObjectId { object_index: 3 };
        let key = DirectPublicationKey {
            stream: 7,
            transaction: 1,
        };
        let raw = PersistentDirectRef::new(4096, 1)?.as_raw();
        let outcome = Arc::new(CommitRecord::pending());
        outcome.commit(3)?;
        chain.register_object_members(key, outcome.clone(), [(object, raw)])?;
        let other = Arc::new(CommitRecord::pending());
        other.commit(3)?;
        let prepared =
            DirectChain::prepare_recovered_state(3, [(key, other, vec![(object, raw)])])?;
        assert!(
            chain
                .preserve_uncovered_checkpoint_members(prepared, |_| Ok(false))
                .is_err()
        );
        assert!(Arc::ptr_eq(
            &chain.publication_outcome(key)?.unwrap(),
            &outcome
        ));
        assert_eq!(chain.outcome(key, raw)?, CommitState::Committed(3));
        Ok(())
    }

    #[test]
    fn unordered_recovered_object_outcomes_merge_the_maximum_committed_timestamp() -> Result<()> {
        let object = ObjectId { object_index: 7 };
        let mut publications = Vec::new();
        for (transaction, timestamp) in [(1, 40), (2, 11), (3, 28)] {
            let outcome = Arc::new(CommitRecord::pending());
            outcome.commit(timestamp)?;
            publications.push((
                DirectPublicationKey {
                    stream: 7,
                    transaction,
                },
                outcome,
                vec![(
                    object,
                    PersistentDirectRef::new(u64::from(transaction) * 4096, 1)?.as_raw(),
                )],
            ));
        }
        let prepared = DirectChain::prepare_recovered_state(40, publications)?;
        let chain = DirectChain::default();
        let old = chain.lock_recovered_install()?.install(prepared);
        drop(old);
        assert_eq!(chain.latest_object_timestamp(object)?, Some(40));
        assert_eq!(chain.next_timestamp()?, 41);
        Ok(())
    }
}
