//! Shared physical membership, outcomes, and scalar navigation certificates.
//!
//! Addresses come from native record words, never from object IDs or ordinals.
//! Predecessors are preparation inputs only; the installed registry retains
//! object identity and an optional current-component ordinal per physical member.

use super::ObjectId;
use super::addressing::{Addressing, SelectedAddressing};
use super::commit_record::{CommitRecord, CommitState};
use crate::prelude::*;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::num::NonZeroU64;
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

#[cfg(all(test, feature = "transaction-address-offset"))]
mod shortening_tests;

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

/// Authenticated preparation input, not permanent predecessor/address metadata.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DirectChainMember {
    pub(crate) object: ObjectId,
    pub(crate) raw: u64,
    pub(crate) predecessor: u64,
    pub(crate) current_chain: bool,
}

/// The caller validates both native records and the predecessor's zero cell
/// under publication admission before registration. The registry rechecks the
/// exact predecessor publication/raw and its scalar tail position under lock.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DirectChainAppend {
    pub(crate) object: ObjectId,
    pub(crate) raw: u64,
    pub(crate) predecessor: Option<(DirectPublicationKey, u64)>,
}

pub(crate) type DirectChainPublication = (
    DirectPublicationKey,
    Arc<CommitRecord>,
    Vec<DirectChainMember>,
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DirectChainPosition {
    object: ObjectId,
    epoch: u64,
    ordinal: Option<NonZeroU64>,
}
impl DirectChainPosition {
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }
    pub(crate) fn ordinal(&self) -> Option<NonZeroU64> {
        self.ordinal
    }
    pub(crate) fn strictly_after(&self, other: &Self) -> Result<bool> {
        ensure!(
            self.object == other.object,
            "direct navigation changes object identity"
        );
        ensure!(
            self.epoch != 0 && self.epoch == other.epoch,
            "direct navigation changes topology epoch"
        );
        let this = self
            .ordinal
            .context("direct navigation target is detached E")?;
        let previous = other
            .ordinal
            .context("direct navigation source is detached E")?;
        Ok(this > previous)
    }
}

/// Exact membership plus shared decision. Only a live User admission may
/// retain this certificate across lookups; the decision itself remains mutable.
#[derive(Clone, Debug)]
pub(crate) struct DirectChainReadCertificate {
    pub(crate) position: DirectChainPosition,
    pub(crate) outcome: Arc<CommitRecord>,
}

#[derive(Clone, Copy, Debug)]
struct Member {
    object: ObjectId,
    ordinal: Option<NonZeroU64>,
}
#[derive(Debug)]
struct Publication {
    outcome: Arc<CommitRecord>,
    members: BTreeMap<u64, Member>,
}
#[derive(Debug)]
struct ObjectState {
    previous_committed_ts: u64,
    latest_outcome: Arc<CommitRecord>,
    tail_ordinal: Option<NonZeroU64>,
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
    epoch: u64,
    revision: u64,
}

// Process-wide uniqueness also prevents a proof from an isolated staging
// registry from matching another registry's epoch. Zero means uninitialized.
static LAST_TOPOLOGY_EPOCH: AtomicU64 = AtomicU64::new(0);
fn fresh_epoch() -> Result<u64> {
    let mut previous = LAST_TOPOLOGY_EPOCH.load(Ordering::Relaxed);
    loop {
        let next = previous
            .checked_add(1)
            .context("direct topology epoch exhausted")?;
        match LAST_TOPOLOGY_EPOCH.compare_exchange_weak(
            previous,
            next,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => return Ok(next),
            Err(actual) => previous = actual,
        }
    }
}
fn next_revision(state: &ChainState) -> Result<u64> {
    state
        .revision
        .checked_add(1)
        .context("direct-chain revision exhausted")
}
fn validate_raw(raw: u64) -> Result<()> {
    ensure!(
        matches!(
            super::direct_address::DirectRef::decode_durable(raw)?,
            super::direct_address::DirectRef::Persistent(_)
        ),
        "direct publication member is not a physical reference"
    );
    Ok(())
}
fn validate_object(object: ObjectId) -> Result<()> {
    ensure!(
        object.object_index < (1u64 << 60),
        "direct object exceeds namespace"
    );
    Ok(())
}
fn merge_object(state: &mut ChainState, object: ObjectId, outcome: &Arc<CommitRecord>) {
    state
        .objects
        .entry(object)
        .and_modify(|current| {
            current.previous_committed_ts = current.committed_timestamp();
            current.latest_outcome = outcome.clone();
        })
        .or_insert_with(|| ObjectState {
            previous_committed_ts: 0,
            latest_outcome: outcome.clone(),
            tail_ordinal: None,
        });
}

/// A fully validated isolated replacement; expected_live binds checkpoint
/// preparation to the exact registry revision seen under publication admission.
#[derive(Debug)]
pub(crate) struct PreparedDirectChainState {
    state: ChainState,
    expected_live: Option<(u64, u64)>,
}
impl PreparedDirectChainState {
    pub(crate) fn timestamp_floor(&self) -> u64 {
        self.state.timestamp_floor
    }
    #[cfg(test)]
    pub(crate) fn validate_checkpoint(&self, chain: &DirectChain) -> Result<()> {
        chain.lock_recovered_install()?.validate_checkpoint(self)
    }
}

/// Keep the displaced registry alive until this and all outer locks are dropped.
pub(crate) struct DirectChainInstallGuard<'a>(MutexGuard<'a, ChainState>);
impl DirectChainInstallGuard<'_> {
    pub(crate) fn timestamp_floor(&self) -> u64 {
        self.0.timestamp_floor
    }
    pub(crate) fn validate_checkpoint(&self, prepared: &PreparedDirectChainState) -> Result<()> {
        if let Some(expected) = prepared.expected_live {
            ensure!(
                expected == (self.0.epoch, self.0.revision),
                "direct-chain checkpoint registry changed after preparation"
            );
        }
        Ok(())
    }
    pub(crate) fn install(
        &mut self,
        mut prepared: PreparedDirectChainState,
    ) -> PreparedDirectChainState {
        // The parent must perform the fallible check BEFORE any shared swap.
        // This assertion prevents an omitted check from silently installing a
        // stale registry; holding this guard makes the checked revision stable.
        assert!(
            self.validate_checkpoint(&prepared).is_ok(),
            "stale direct-chain checkpoint install"
        );
        prepared.state.timestamp_floor = prepared.state.timestamp_floor.max(self.0.timestamp_floor);
        core::mem::swap(&mut *self.0, &mut prepared.state);
        prepared.expected_live = None;
        prepared
    }
    /// Cold recovery also replaces the parent's clocks/histories quiescently.
    pub(crate) fn install_recovered(
        &mut self,
        mut prepared: PreparedDirectChainState,
    ) -> PreparedDirectChainState {
        assert!(
            self.validate_checkpoint(&prepared).is_ok(),
            "stale direct-chain recovery install"
        );
        core::mem::swap(&mut *self.0, &mut prepared.state);
        prepared.expected_live = None;
        prepared
    }
}

/// Rule B (design 2026-11-20, Phase 3c notes) applies in the selected build:
/// its addressing keeps physical version chains
/// (`Addressing::OUT_OF_PLACE_HISTORY_IN_RECORDS`, offsets), whose roots in
/// the direct-chain registry are the durable births of promotions. Every
/// logging scheme then applies it (an aborted publication's births are
/// forgotten, recovery drops orphan births), so every scheme counts it in
/// [`DirectChainCounters`]. The object table resolves identities and keeps no
/// chains: no rule B, no counters.
pub(crate) const RULE_B: bool = <SelectedAddressing as Addressing>::OUT_OF_PLACE_HISTORY_IN_RECORDS;

/// Counter slots of [`DirectChainCounters`]: none where rule B does not apply.
const RULE_B_SLOTS: usize = if RULE_B { 2 } else { 0 };
const ABORTED_BIRTHS_FORGOTTEN: usize = 0;
const ORPHAN_BIRTHS_DROPPED: usize = 1;

/// Rule B's counters, kept by the direct-chain registry of the region
/// runtime in every logging scheme (the benchmark reports carry them in
/// `metrics.in_place`): running totals of
///
/// - `aborted_births_forgotten`: births of an aborted publication that the
///   registry forgot in-process ([`DirectChain::forget_aborted_births`], the
///   abort path);
/// - `orphan_births_dropped`: orphan births that scan recovery dropped from
///   the recovered topology ([`DirectChain::count_orphan_births_dropped`],
///   from `direct_chain_recovery`'s count).
///
/// Neither runs on a commit's path. Relaxed: each is a statistic read by
/// [`DirectChain::counters`], ordered with nothing. Zero-sized where rule B
/// does not apply ([`RULE_B`]), so those builds count nothing and keep their
/// layout.
#[derive(Default)]
pub(crate) struct DirectChainCounters([AtomicU64; RULE_B_SLOTS]);

impl DirectChainCounters {
    #[inline]
    fn add(&self, slot: usize, count: u64) {
        if let Some(cell) = self.0.get(slot) {
            cell.fetch_add(count, Ordering::Relaxed);
        }
    }

    fn load(&self, slot: usize) -> u64 {
        self.0
            .get(slot)
            .map_or(0, |cell| cell.load(Ordering::Relaxed))
    }
}

impl core::fmt::Debug for DirectChainCounters {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DirectChainCounters")
            .field(
                "aborted_births_forgotten",
                &self.load(ABORTED_BIRTHS_FORGOTTEN),
            )
            .field("orphan_births_dropped", &self.load(ORPHAN_BIRTHS_DROPPED))
            .finish()
    }
}

/// A snapshot of [`DirectChainCounters`] ([`DirectChain::counters`]).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct DirectChainCountersSnapshot {
    pub(crate) aborted_births_forgotten: u64,
    pub(crate) orphan_births_dropped: u64,
}

#[cfg(test)]
impl DirectChainCountersSnapshot {
    /// Every counter by name (benchmark reports; all running totals).
    pub(crate) fn fields(&self) -> Vec<(&'static str, u64)> {
        vec![
            ("aborted_births_forgotten", self.aborted_births_forgotten),
            ("orphan_births_dropped", self.orphan_births_dropped),
        ]
    }
}

#[derive(Debug, Default)]
pub(crate) struct DirectChain {
    state: Mutex<ChainState>,
    counters: DirectChainCounters,
}
impl DirectChain {
    /// Rule B's counters, where rule B applies ([`RULE_B`]).
    pub(crate) fn counters(&self) -> Option<DirectChainCountersSnapshot> {
        RULE_B.then(|| DirectChainCountersSnapshot {
            aborted_births_forgotten: self.counters.load(ABORTED_BIRTHS_FORGOTTEN),
            orphan_births_dropped: self.counters.load(ORPHAN_BIRTHS_DROPPED),
        })
    }

    /// Count the orphan births scan recovery dropped (rule B's recovery
    /// half, `direct_chain_recovery::finish`). Called once per recovery, by
    /// the recovery staging's install (`PreparedDirectChainInstall`).
    pub(crate) fn count_orphan_births_dropped(&self, orphans: u64) {
        self.counters.add(ORPHAN_BIRTHS_DROPPED, orphans);
    }

    /// Drain an isolated recovery registry. The caller installs this state
    /// later under the complete live-runtime recovery lock set.
    pub(crate) fn take_prepared_state(&self) -> Result<PreparedDirectChainState> {
        let mut guard = self.lock_recovered_install()?;
        Ok(PreparedDirectChainState {
            state: core::mem::take(&mut *guard.0),
            expected_live: None,
        })
    }

    /// Physical object versions the registry still tracks. Under offset
    /// addressing this is the object history that MVCC payload chains hold
    /// under the object table.
    #[cfg(test)]
    pub(crate) fn member_count_for_test(&self) -> Result<usize> {
        let guard = self.lock_recovered_install()?;
        Ok(guard.0.publications.values().map(|p| p.members.len()).sum())
    }

    pub(crate) fn lock_recovered_install(&self) -> Result<DirectChainInstallGuard<'_>> {
        Ok(DirectChainInstallGuard(self.state.lock().map_err(
            |_| crate::format_err!("direct-chain outcome lock is poisoned"),
        )?))
    }

    /// New descriptors are already bound to their actual publication owner by
    /// native authentication. No registry scan substitutes for that authority.
    /// All fallible checks precede mutation; installation failure afterwards
    /// must retain publication admission and quarantine, never reuse the rank.
    pub(crate) fn register_object_members(
        &self,
        key: DirectPublicationKey,
        outcome: Arc<CommitRecord>,
        members: impl IntoIterator<Item = DirectChainAppend>,
    ) -> Result<()> {
        let members = members.into_iter().collect::<Vec<_>>();
        ensure!(!members.is_empty(), "direct publication has no members");
        let mut raws = BTreeSet::new();
        let mut objects = BTreeSet::new();
        for member in &members {
            validate_raw(member.raw)?;
            validate_object(member.object)?;
            ensure!(
                raws.insert(member.raw),
                "duplicate direct append physical member"
            );
            ensure!(
                objects.insert(member.object),
                "duplicate direct append object"
            );
            if let Some((_, raw)) = member.predecessor {
                validate_raw(raw)?;
                ensure!(raw != member.raw, "direct append is its own predecessor");
            }
        }
        let mut guard = self.lock_recovered_install()?;
        let state = &mut *guard.0;
        if let Some(existing) = state.publications.get(&key) {
            ensure!(
                Arc::ptr_eq(&existing.outcome, &outcome),
                "direct publication key already belongs to another outcome"
            );
        }
        let mut additions = Vec::new();
        for member in members {
            let predecessor = match member.predecessor {
                Some((previous_key, previous_raw)) => {
                    let previous = state
                        .publications
                        .get(&previous_key)
                        .and_then(|p| p.members.get(&previous_raw))
                        .context("direct append predecessor lacks exact publication membership")?;
                    ensure!(
                        previous.object == member.object,
                        "direct append predecessor changes object identity"
                    );
                    Some(
                        previous
                            .ordinal
                            .context("direct append predecessor is detached E")?,
                    )
                }
                None => None,
            };
            let ordinal = NonZeroU64::new(match predecessor {
                Some(rank) => rank
                    .get()
                    .checked_add(1)
                    .context("direct ordinal exhausted")?,
                None => 1,
            })
            .unwrap();
            if let Some(existing) = state
                .publications
                .get(&key)
                .and_then(|p| p.members.get(&member.raw))
            {
                ensure!(
                    existing.object == member.object && existing.ordinal == Some(ordinal),
                    "direct re-registration changes member identity or position"
                );
                continue;
            }
            let tail = state
                .objects
                .get(&member.object)
                .and_then(|o| o.tail_ordinal);
            ensure!(
                tail == predecessor,
                "direct append predecessor is not the certified tail"
            );
            additions.push((member.object, member.raw, ordinal));
        }
        if additions.is_empty() {
            return Ok(());
        }
        let revision = next_revision(state)?;
        let epoch = if state.epoch == 0 {
            fresh_epoch()?
        } else {
            state.epoch
        };
        for &(object, _, ordinal) in &additions {
            merge_object(state, object, &outcome);
            state.objects.get_mut(&object).unwrap().tail_ordinal = Some(ordinal);
        }
        let publication = state
            .publications
            .entry(key)
            .or_insert_with(|| Publication {
                outcome,
                members: BTreeMap::new(),
            });
        for (object, raw, ordinal) in additions {
            publication.members.insert(
                raw,
                Member {
                    object,
                    ordinal: Some(ordinal),
                },
            );
        }
        state.epoch = epoch;
        state.revision = revision;
        Ok(())
    }

    /// Rule B (design 2026-11-20, Phase 3c notes; model
    /// `tests/transaction_gc_tla/aborted_births`): an aborted birth is
    /// garbage, not history. Once `key`'s outcome is aborted in-process,
    /// forget every member of it that is its object's birth (rank 1, the
    /// object's tail, and the object never committed): no committed record
    /// names it and no alias routes through it (local handles are relocated
    /// only after a commit point), so a later promotion of the same object is
    /// a new root again. Recovery drops the durable body the same way
    /// (`direct_chain_recovery`, `prepare_recovered_state`), and the next GC
    /// capture, which selects the registry's members, does not keep it. An
    /// aborted member with a predecessor stays: it routes the aliases of an
    /// existing object.
    #[cold]
    #[inline(never)]
    /// Returns how many births it forgot, which it also counts
    /// (`DirectChainCounters`, `aborted_births_forgotten`).
    pub(crate) fn forget_aborted_births(&self, key: DirectPublicationKey) -> Result<u64> {
        let mut guard = self.lock_recovered_install()?;
        let state = &mut *guard.0;
        let Some(publication) = state.publications.get(&key) else {
            return Ok(0);
        };
        ensure!(
            publication.outcome.state() == CommitState::Aborted,
            "only an aborted publication forgets its births"
        );
        let first = NonZeroU64::MIN;
        let births = publication
            .members
            .iter()
            .filter(|(_, member)| {
                member.ordinal == Some(first)
                    && state.objects.get(&member.object).is_some_and(|object| {
                        object.tail_ordinal == Some(first) && object.committed_timestamp() == 0
                    })
            })
            .map(|(&raw, member)| (raw, member.object))
            .collect::<Vec<_>>();
        if births.is_empty() {
            return Ok(0);
        }
        let forgotten = u64::try_from(births.len())?;
        let revision = next_revision(state)?;
        let publication = state.publications.get_mut(&key).unwrap();
        for (raw, _) in &births {
            publication.members.remove(raw);
        }
        if publication.members.is_empty() {
            state.publications.remove(&key);
        }
        for (_, object) in births {
            state.objects.remove(&object);
        }
        state.revision = revision;
        self.counters.add(ABORTED_BIRTHS_FORGOTTEN, forgotten);
        Ok(forgotten)
    }

    /// Members the registry tracks for `object` (current and detached).
    #[cfg(test)]
    pub(crate) fn object_member_count_for_test(&self, object: ObjectId) -> Result<usize> {
        let guard = self.lock_recovered_install()?;
        Ok(guard
            .0
            .publications
            .values()
            .flat_map(|p| p.members.values())
            .filter(|member| member.object == object)
            .count())
    }

    pub(crate) fn read_certificate(
        &self,
        key: DirectPublicationKey,
        raw: u64,
        object: ObjectId,
    ) -> Result<DirectChainReadCertificate> {
        let guard = self.lock_recovered_install()?;
        let publication = guard
            .0
            .publications
            .get(&key)
            .context("direct version has no registered publication outcome")?;
        let member = publication
            .members
            .get(&raw)
            .context("direct version is not a validated publication member")?;
        ensure!(
            member.object == object,
            "direct navigation changes object identity"
        );
        Ok(DirectChainReadCertificate {
            position: DirectChainPosition {
                object,
                epoch: guard.0.epoch,
                ordinal: member.ordinal,
            },
            outcome: publication.outcome.clone(),
        })
    }

    pub(crate) fn navigation_position(
        &self,
        key: DirectPublicationKey,
        raw: u64,
        object: ObjectId,
    ) -> Result<DirectChainPosition> {
        let guard = self.lock_recovered_install()?;
        let member = guard
            .0
            .publications
            .get(&key)
            .and_then(|p| p.members.get(&raw))
            .context("direct version is not a validated publication member")?;
        ensure!(
            member.object == object,
            "direct navigation changes object identity"
        );
        Ok(DirectChainPosition {
            object,
            epoch: guard.0.epoch,
            ordinal: member.ordinal,
        })
    }
    pub(crate) fn latest_object_timestamp(&self, object: ObjectId) -> Result<Option<u64>> {
        let guard = self.lock_recovered_install()?;
        Ok(guard
            .0
            .objects
            .get(&object)
            .map(ObjectState::committed_timestamp))
    }

    /// Complete canonical topology input, including every current member and
    /// detached E member. Saved mutable cells, stamps, and input order do not
    /// establish rank. All predecessor indexes below are temporary RAM scratch.
    pub(crate) fn prepare_recovered_state(
        timestamp_floor: u64,
        publications: impl IntoIterator<Item = DirectChainPublication>,
    ) -> Result<PreparedDirectChainState> {
        ensure!(
            timestamp_floor < u64::MAX,
            "invalid recovered direct-chain timestamp floor"
        );
        let mut state = ChainState {
            timestamp_floor,
            ..Default::default()
        };
        let mut topology = BTreeMap::new();
        // Rule B, as in `direct_chain_recovery`: a current member of an
        // aborted publication that names no predecessor and is no
        // member's predecessor is an orphan birth, not part of the topology.
        let publications = publications.into_iter().collect::<Vec<_>>();
        let named = publications
            .iter()
            .flat_map(|(_, _, members)| members.iter().map(|m| m.predecessor))
            .filter(|&predecessor| predecessor != 0)
            .collect::<BTreeSet<_>>();
        let publications = publications.into_iter().filter_map(|(key, outcome, members)| {
            // Only an aborted publication loses members; an empty or pending
            // one is refused below.
            if members.is_empty() || outcome.state() != CommitState::Aborted {
                return Some((key, outcome, members));
            }
            let members = members
                .into_iter()
                .filter(|m| !m.current_chain || m.predecessor != 0 || named.contains(&m.raw))
                .collect::<Vec<_>>();
            (!members.is_empty()).then_some((key, outcome, members))
        });
        for (key, outcome, members) in publications {
            ensure!(
                !members.is_empty(),
                "recovered direct publication has no members"
            );
            ensure!(
                !state.publications.contains_key(&key),
                "duplicate recovered direct publication key"
            );
            match outcome.state() {
                CommitState::Committed(timestamp) => ensure!(
                    timestamp > 0 && timestamp <= timestamp_floor,
                    "recovered direct outcome exceeds timestamp floor"
                ),
                CommitState::Aborted => {}
                CommitState::Pending => bail!("recovered direct outcome is still pending"),
            }
            let mut physical = BTreeMap::new();
            for member in members {
                validate_object(member.object)?;
                validate_raw(member.raw)?;
                if member.predecessor != 0 {
                    validate_raw(member.predecessor)?;
                }
                ensure!(
                    member.current_chain || member.predecessor == 0,
                    "detached E member has a live predecessor"
                );
                ensure!(
                    member.current_chain || matches!(outcome.state(), CommitState::Committed(_)),
                    "detached E member is not committed"
                );
                ensure!(
                    topology.insert(member.raw, (key, member)).is_none(),
                    "duplicate recovered direct physical member"
                );
                merge_object(&mut state, member.object, &outcome);
                physical.insert(
                    member.raw,
                    Member {
                        object: member.object,
                        ordinal: None,
                    },
                );
            }
            state.publications.insert(
                key,
                Publication {
                    outcome,
                    members: physical,
                },
            );
        }
        let mut roots = BTreeMap::new();
        let mut successors = BTreeMap::new();
        let mut expected = 0usize;
        for (&raw, &(_, member)) in &topology {
            if !member.current_chain {
                continue;
            }
            expected += 1;
            if member.predecessor == 0 {
                ensure!(
                    roots.insert(member.object, raw).is_none(),
                    "multiple current direct roots for one object"
                );
            } else {
                let (_, previous) = topology
                    .get(&member.predecessor)
                    .context("current direct predecessor is missing or superseded")?;
                ensure!(
                    previous.current_chain && previous.object == member.object,
                    "current direct predecessor changes identity or component"
                );
                ensure!(
                    successors.insert(member.predecessor, raw).is_none(),
                    "forked current direct chain"
                );
            }
        }
        let mut reached = BTreeSet::new();
        for (object, root) in roots {
            let mut cursor = Some(root);
            let mut rank = 0u64;
            while let Some(raw) = cursor {
                ensure!(
                    reached.insert(raw),
                    "cyclic or merged current direct topology"
                );
                rank = rank.checked_add(1).context("direct ordinal exhausted")?;
                let ordinal = NonZeroU64::new(rank).unwrap();
                let (key, _) = topology.get(&raw).unwrap();
                state
                    .publications
                    .get_mut(key)
                    .unwrap()
                    .members
                    .get_mut(&raw)
                    .unwrap()
                    .ordinal = Some(ordinal);
                state.objects.get_mut(&object).unwrap().tail_ordinal = Some(ordinal);
                cursor = successors.get(&raw).copied();
            }
        }
        ensure!(
            reached.len() == expected,
            "current direct topology has disconnected or cyclic members"
        );
        state.epoch = fresh_epoch()?;
        Ok(PreparedDirectChainState {
            state,
            expected_live: None,
        })
    }

    /// Preserve old ranks only for exact selected members, plus every uncovered
    /// registration (including pending/aborted outcomes). No predecessors need
    /// to remain in RAM: contiguous old ranks prove the entire retained chain.
    pub(crate) fn preserve_uncovered_checkpoint_members(
        &self,
        prepared: PreparedDirectChainState,
        covered: impl FnMut(DirectPublicationKey) -> Result<bool>,
    ) -> Result<PreparedDirectChainState> {
        self.prepare_checkpoint(prepared, covered, None::<fn(_) -> Result<bool>>)
    }

    /// EXPLICIT normalized producer path. Prefer exact preservation. A changed
    /// topology can use the already validated fresh registry ONLY when every
    /// uncovered publication is aborted and `discharged` (its physical bodies
    /// lie in history the selected bundle retires), with compatible/repaired
    /// native cells under the parent's exclusive installation admission.
    /// Never a generic fallback: a pending or committed uncovered publication,
    /// or an aborted one the bundle does not discharge, still fails.
    pub(crate) fn prepare_normalized_checkpoint(
        &self,
        prepared: PreparedDirectChainState,
        covered: impl FnMut(DirectPublicationKey) -> Result<bool>,
        discharged: impl FnMut(DirectPublicationKey) -> Result<bool>,
    ) -> Result<PreparedDirectChainState> {
        self.prepare_checkpoint(prepared, covered, Some(discharged))
    }

    fn prepare_checkpoint<D: FnMut(DirectPublicationKey) -> Result<bool>>(
        &self,
        mut prepared: PreparedDirectChainState,
        mut covered: impl FnMut(DirectPublicationKey) -> Result<bool>,
        normalized: Option<D>,
    ) -> Result<PreparedDirectChainState> {
        ensure!(
            prepared.expected_live.is_none(),
            "direct checkpoint state was already bound"
        );
        let guard = self.lock_recovered_install()?;
        let live = &*guard.0;
        let revision = next_revision(live)?;
        let mut uncovered = BTreeSet::new();
        for (&key, publication) in &live.publications {
            if covered(key)? {
                ensure!(
                    publication.outcome.state() != CommitState::Pending,
                    "checkpoint covers a pending publication owner"
                );
            } else {
                uncovered.insert(key);
            }
        }
        let preserve = preserve_checkpoint(live, &mut prepared.state, &uncovered);
        if let Err(error) = preserve {
            // preserve_checkpoint performs all checks before mutating prepared.
            let Some(mut discharged) = normalized else {
                return Err(error);
            };
            // An aborted publication is never visible and routes no alias
            // once normalization has rewritten every alias to its copy. When
            // the bundle also retires its bodies, nothing names it afterwards.
            for &key in &uncovered {
                if live.publications[&key].outcome.state() != CommitState::Aborted
                    || !discharged(key)?
                {
                    return Err(error);
                }
            }
            // No unvalidated topology is constructed here: prepare_recovered_state
            // authenticated complete selected predecessor coverage already.
            prepared.state.timestamp_floor =
                prepared.state.timestamp_floor.max(live.timestamp_floor);
        }
        prepared.state.revision = revision;
        prepared.expected_live = Some((live.epoch, live.revision));
        Ok(prepared)
    }

    pub(crate) fn outcome(&self, key: DirectPublicationKey, raw: u64) -> Result<CommitState> {
        let guard = self.lock_recovered_install()?;
        let publication = guard
            .0
            .publications
            .get(&key)
            .context("direct version has no registered publication outcome")?;
        ensure!(
            publication.members.contains_key(&raw),
            "direct version is not a validated publication member"
        );
        Ok(publication.outcome.state())
    }
    pub(crate) fn publication_outcome(
        &self,
        key: DirectPublicationKey,
    ) -> Result<Option<Arc<CommitRecord>>> {
        let guard = self.lock_recovered_install()?;
        Ok(guard.0.publications.get(&key).map(|p| p.outcome.clone()))
    }
    pub(crate) fn timestamp_floor(&self) -> Result<u64> {
        Ok(self.lock_recovered_install()?.0.timestamp_floor)
    }
    pub(crate) fn next_timestamp(&self) -> Result<u64> {
        self.timestamp_floor()?
            .checked_add(1)
            .filter(|t| *t < u64::MAX)
            .context("direct-chain timestamp exhausted")
    }
    pub(crate) fn observe_timestamp(&self, timestamp: u64) -> Result<()> {
        ensure!(timestamp < u64::MAX, "invalid direct-chain timestamp");
        let mut guard = self.lock_recovered_install()?;
        if timestamp > guard.0.timestamp_floor {
            let revision = next_revision(&guard.0)?;
            guard.0.timestamp_floor = timestamp;
            guard.0.revision = revision;
        }
        Ok(())
    }
}

/// Validate the entire exact membership merge BEFORE modifying staged state.
fn preserve_checkpoint(
    live: &ChainState,
    selected: &mut ChainState,
    uncovered: &BTreeSet<DirectPublicationKey>,
) -> Result<()> {
    let mut ranks: BTreeMap<ObjectId, BTreeSet<NonZeroU64>> = BTreeMap::new();
    let mut physical = BTreeMap::new();
    for (&key, publication) in &selected.publications {
        let old = live
            .publications
            .get(&key)
            .context("checkpoint changes direct publication membership")?;
        ensure!(
            Arc::ptr_eq(&old.outcome, &publication.outcome),
            "checkpoint changes a shared direct outcome"
        );
        for (&raw, member) in &publication.members {
            let previous = old
                .members
                .get(&raw)
                .context("checkpoint changes a physical direct member")?;
            ensure!(
                previous.object == member.object
                    && previous.ordinal.is_some() == member.ordinal.is_some(),
                "checkpoint changes a direct member identity or current role"
            );
            physical.insert(raw, key);
            if let Some(ordinal) = previous.ordinal {
                ensure!(
                    ranks.entry(previous.object).or_default().insert(ordinal),
                    "duplicate current direct ordinal"
                );
            }
        }
    }
    for key in uncovered {
        let publication = &live.publications[key];
        for (&raw, member) in &publication.members {
            if let Some(previous_key) = physical.insert(raw, *key) {
                ensure!(
                    previous_key == *key,
                    "uncovered member conflicts with selected publication membership"
                );
                continue;
            }
            if let Some(ordinal) = member.ordinal {
                ensure!(
                    ranks.entry(member.object).or_default().insert(ordinal),
                    "duplicate current direct ordinal"
                );
            }
        }
    }
    for (object, ordinals) in &ranks {
        let tail = live
            .objects
            .get(object)
            .and_then(|o| o.tail_ordinal)
            .context("retained current object has no certified tail ordinal")?;
        let mut expected = 0u64;
        for rank in ordinals {
            expected = expected
                .checked_add(1)
                .context("direct ordinal exhausted")?;
            ensure!(
                rank.get() == expected,
                "checkpoint drops a current direct predecessor rank"
            );
        }
        ensure!(
            expected == tail.get(),
            "checkpoint drops a current direct suffix rank"
        );
    }
    // All semantic checks above succeeded; only infallible merges remain.
    for (&key, publication) in &mut selected.publications {
        let old = &live.publications[&key];
        for (&raw, member) in &mut publication.members {
            *member = old.members[&raw];
        }
    }
    let mut retained_outcomes = BTreeSet::new();
    for key in uncovered {
        let old = &live.publications[key];
        retained_outcomes.insert(Arc::as_ptr(&old.outcome));
        selected
            .publications
            .entry(*key)
            .or_insert_with(|| Publication {
                outcome: old.outcome.clone(),
                members: BTreeMap::new(),
            })
            .members
            .extend(old.members.iter().map(|(&raw, &member)| (raw, member)));
    }
    for key in uncovered {
        let old = &live.publications[key];
        for member in old.members.values() {
            merge_object(selected, member.object, &old.outcome);
        }
    }
    for (&object, previous) in &live.objects {
        if let Some(replacement) = selected.objects.get_mut(&object) {
            replacement.previous_committed_ts = replacement
                .committed_timestamp()
                .max(previous.committed_timestamp());
            if retained_outcomes.contains(&Arc::as_ptr(&previous.latest_outcome)) {
                replacement.latest_outcome = previous.latest_outcome.clone();
            }
        }
    }
    for (&object, replacement) in &mut selected.objects {
        replacement.tail_ordinal = ranks.get(&object).and_then(|r| r.last().copied());
    }
    selected.epoch = live.epoch;
    selected.timestamp_floor = selected.timestamp_floor.max(live.timestamp_floor);
    Ok(())
}
