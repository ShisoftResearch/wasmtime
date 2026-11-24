//! Bounded process-local source guards and physical-transition exclusions.
//!
//! The parent must hold its `gc_state` admission/authority interlock while
//! calling `acquire` or `begin_retirement`. The registry's mutex serializes both
//! transitions with guard release; lock ordering is gc_state -> registry, never
//! the reverse. No callback, backend access, or gc_state lock occurs here.
//!
//! Acquisition is provisional: the caller must validate the actual backend
//! generation/framing before exposing bytes. The pending lease already excludes
//! retirement while that validation runs outside the locks. This registry is
//! neither durable generation authority nor a persistent reservation journal.
//! The parent must keep one registry for the backend lifetime and may not reset
//! it to bypass outstanding leases/intents. Recovered backend authority, not a
//! surviving process-local registry, governs after a process crash.

use crate::prelude::*;
#[cfg(test)]
use crate::runtime::transaction::persist::ObjectSourceRef;
use crate::runtime::vm::block_region::StorageExecutionOwner;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

/// Hard limits bound each operation's cell probes, not mutex scheduling time.
pub(crate) const MAX_SOURCE_LEASES: usize = 4096;
pub(crate) const MAX_RETIREMENT_INTENTS: usize = 256;

// Registry identities are process-local and never reused. This scalar prevents
// a token from another registry (or an already-dropped registry) resolving a
// coincidentally matching cell/serial. It does not track allocations or sources.
static NEXT_REGISTRY_ID: AtomicU64 = AtomicU64::new(1);

/// Physical extent protected by a read or a backend transition. Object/record
/// versions belong to the caller's owned descriptor; they do not partition the
/// physical exclusion domain. Neither does `generation`: an old reader must
/// block overlapping reuse even if the proposed generation is different.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SourceKey {
    pub(crate) incarnation_high: u64,
    pub(crate) incarnation_low: u64,
    pub(crate) region: u32,
    pub(crate) chunk: u32,
    pub(crate) span_blocks: u32,
    pub(crate) generation: u32,
}

impl SourceKey {
    /// Derive a provisional physical exclusion span from a raw directory
    /// descriptor. `record_len` excludes the 24-byte outer publication header.
    /// This performs no I/O and certifies neither backend generation nor extent
    /// ownership/framing: the caller must still validate those after pinning.
    #[cfg(test)]
    pub(crate) fn from_object_source(source: ObjectSourceRef, block_size: usize) -> Result<Self> {
        source.validate()?;
        ensure!(block_size > 0, "source lease block size is zero");
        let block_size = u64::try_from(block_size).context("source lease block size overflow")?;
        let offset = u64::from(source.offset);
        ensure!(
            offset < block_size,
            "source lease offset is outside its block"
        );
        let last_offset = offset
            .checked_add(24)
            .and_then(|n| n.checked_add(source.record_len))
            .and_then(|n| n.checked_sub(1))
            .context("source lease record end overflow")?;
        let last_block = u64::from(source.block)
            .checked_add(last_offset / block_size)
            .context("source lease last block overflow")?;
        u32::try_from(last_block).context("source lease last block exceeds address space")?;
        let span_blocks = last_block
            .checked_sub(u64::from(source.chunk))
            .and_then(|n| n.checked_add(1))
            .context("source lease chunk span overflow")?;
        let key = Self {
            incarnation_high: source.incarnation_high,
            incarnation_low: source.incarnation_low,
            region: source.region,
            chunk: source.chunk,
            span_blocks: u32::try_from(span_blocks)
                .context("source lease chunk span exceeds u32")?,
            generation: source.generation,
        };
        key.validate()?;
        Ok(key)
    }

    pub(crate) fn validate(self) -> Result<()> {
        ensure!(
            self.incarnation_high != 0 || self.incarnation_low != 0,
            "source lease has no storage incarnation"
        );
        ensure!(self.span_blocks > 0, "source lease has empty block range");
        let end = u64::from(self.chunk)
            .checked_add(u64::from(self.span_blocks))
            .context("source lease block range overflow")?;
        ensure!(
            end <= u64::from(u32::MAX) + 1,
            "source lease block range exceeds address space"
        );
        Ok(())
    }

    /// Checked half-open physical overlap, intentionally ignoring generation.
    pub(crate) fn overlaps(self, other: Self) -> Result<bool> {
        self.validate()?;
        other.validate()?;
        Ok(self.overlaps_validated(other))
    }

    fn overlaps_validated(self, other: Self) -> bool {
        self.incarnation_high == other.incarnation_high
            && self.incarnation_low == other.incarnation_low
            && self.region == other.region
            && u64::from(self.chunk) < u64::from(other.chunk) + u64::from(other.span_blocks)
            && u64::from(other.chunk) < u64::from(self.chunk) + u64::from(self.span_blocks)
    }
}

#[derive(Clone, Copy, Debug)]
struct LeaseCell {
    serial: u64,
    key: SourceKey,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum IntentStatus {
    Pending,
    Quarantined,
}

#[derive(Clone, Copy, Debug)]
struct IntentCell {
    serial: u64,
    key: SourceKey,
    status: IntentStatus,
}

#[derive(Debug)]
struct State {
    // Allocated once at construction, never resized by acquire/clone/retire.
    leases: Vec<Option<LeaseCell>>,
    intents: Vec<Option<IntentCell>>,
    next_serial: u64,
    live_leases: usize,
    live_intents: usize,
    quarantined_intents: usize,
}

impl State {
    fn serial(&mut self) -> Result<u64> {
        let next = self
            .next_serial
            .checked_add(1)
            .context("source lease serial exhausted")?;
        self.next_serial = next;
        Ok(next)
    }
}

#[derive(Debug)]
struct Shared {
    id: u64,
    // Every guard and retirement token retains Shared. Keep the owner's backing
    // lifetime pins alive even after the last Store and Runtime have dropped;
    // this Arc deliberately has no reference back to the runtime.
    _execution_owner: Arc<StorageExecutionOwner>,
    state: Mutex<State>,
}

/// A small clonable handle. Clone shares one fixed reservation, not a new table.
#[derive(Clone, Debug)]
pub(crate) struct SourceLeaseRegistry(Arc<Shared>);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RegistryUsage {
    pub(crate) lease_capacity: usize,
    pub(crate) intent_capacity: usize,
    pub(crate) live_leases: usize,
    pub(crate) live_intents: usize,
    pub(crate) quarantined_intents: usize,
    /// Acquire/clone/begin inspect at most this many preallocated cells.
    pub(crate) max_scan_cells: usize,
    /// Actual reserved backing storage, excluding the constant Arc/Mutex owner.
    pub(crate) cell_bytes: usize,
}

/// Private construction and registry+serial binding prevent cross-registry and
/// stale-slot resolution. Keep this copy before starting backend I/O so an
/// uncertain outcome can be resolved even after dropping its token.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RetirementId {
    registry: u64,
    slot: usize,
    serial: u64,
}

/// Both outcomes require explicit backend rediscovery/proof by the caller.
/// Unknown/lost-ack outcomes are deliberately unrepresentable here.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RetirementOutcome {
    Committed,
    Rejected,
}

impl SourceLeaseRegistry {
    #[cfg(test)]
    pub(crate) fn new(lease_capacity: usize, intent_capacity: usize) -> Result<Self> {
        Self::new_with_execution_owner(
            lease_capacity,
            intent_capacity,
            Arc::new(StorageExecutionOwner::new()),
        )
    }

    pub(crate) fn new_with_execution_owner(
        lease_capacity: usize,
        intent_capacity: usize,
        execution_owner: Arc<StorageExecutionOwner>,
    ) -> Result<Self> {
        ensure!(
            (1..=MAX_SOURCE_LEASES).contains(&lease_capacity),
            "invalid source lease capacity"
        );
        ensure!(
            (1..=MAX_RETIREMENT_INTENTS).contains(&intent_capacity),
            "invalid retirement intent capacity"
        );
        let mut leases = Vec::new();
        leases
            .try_reserve_exact(lease_capacity)
            .context("cannot reserve source lease cells")?;
        leases.resize(lease_capacity, None);
        let mut intents = Vec::new();
        intents
            .try_reserve_exact(intent_capacity)
            .context("cannot reserve retirement intent cells")?;
        intents.resize(intent_capacity, None);
        let id = NEXT_REGISTRY_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| crate::format_err!("source lease registry identity exhausted"))?;
        Ok(Self(Arc::new(Shared {
            id,
            _execution_owner: execution_owner,
            state: Mutex::new(State {
                leases,
                intents,
                next_serial: 0,
                live_leases: 0,
                live_intents: 0,
                quarantined_intents: 0,
            }),
        })))
    }

    fn lock(&self) -> Result<MutexGuard<'_, State>> {
        self.0
            .state
            .lock()
            .map_err(|_| crate::format_err!("source lease registry poisoned"))
    }

    /// Register beneath the parent's gc_state authority check; then validate
    /// backend generation outside both locks before allowing user/source access.
    /// At most intent_capacity + lease_capacity cell probes; no allocation.
    pub(crate) fn acquire(&self, key: SourceKey) -> Result<SourceLease> {
        key.validate()?;
        let mut state = self.lock()?;
        ensure!(
            !state
                .intents
                .iter()
                .flatten()
                .any(|intent| intent.key.overlaps_validated(key)),
            "source span is retiring or quarantined"
        );
        let slot = state
            .leases
            .iter()
            .position(Option::is_none)
            .context("source lease capacity exhausted")?;
        let serial = state.serial()?;
        state.leases[slot] = Some(LeaseCell { serial, key });
        state.live_leases += 1;
        Ok(SourceLease {
            registry: self.clone(),
            slot,
            serial,
            key,
        })
    }

    /// Conservative cleanup probe, not permission to retire. At most the
    /// fixed lease capacity is scanned; generation cannot hide physical ABA.
    pub(crate) fn span_is_pinned(&self, key: SourceKey) -> Result<bool> {
        key.validate()?;
        Ok(self
            .lock()?
            .leases
            .iter()
            .flatten()
            .any(|lease| lease.key.overlaps_validated(key)))
    }

    /// Register an exclusion before backend I/O. Existing live leases and
    /// retiring/quarantined spans block this transition regardless of generation.
    /// Parent checks all non-lease dependency authority under gc_state as well.
    /// At most lease_capacity + intent_capacity cell probes; no allocation.
    #[cfg(test)]
    pub(crate) fn begin_retirement(&self, key: SourceKey) -> Result<RetirementToken> {
        self.try_begin_retirement(key)?
            .context("source retirement blocked by leases, intents, or capacity")
    }

    /// Atomic backpressure outcome. No intent is installed on refusal.
    pub(crate) fn try_begin_retirement(&self, key: SourceKey) -> Result<Option<RetirementToken>> {
        key.validate()?;
        let mut state = self.lock()?;
        if state
            .leases
            .iter()
            .flatten()
            .any(|lease| lease.key.overlaps_validated(key))
        {
            return Ok(None);
        }
        let mut free = None;
        for (slot, intent) in state.intents.iter().enumerate() {
            if let Some(intent) = intent {
                if intent.key.overlaps_validated(key) {
                    return Ok(None);
                }
            } else if free.is_none() {
                free = Some(slot);
            }
        }
        let Some(slot) = free else {
            return Ok(None);
        };
        let serial = state.serial()?;
        state.intents[slot] = Some(IntentCell {
            serial,
            key,
            status: IntentStatus::Pending,
        });
        state.live_intents += 1;
        let id = RetirementId {
            registry: self.0.id,
            slot,
            serial,
        };
        Ok(Some(RetirementToken {
            registry: self.clone(),
            id: Some(id),
            key,
        }))
    }

    fn finish(
        &self,
        id: RetirementId,
        status: IntentStatus,
        _outcome: RetirementOutcome,
    ) -> Result<()> {
        ensure!(
            id.registry == self.0.id,
            "retirement intent belongs to another registry"
        );
        let mut state = self.lock()?;
        let intent = state
            .intents
            .get(id.slot)
            .and_then(Option::as_ref)
            .context("retirement intent is no longer live")?;
        ensure!(
            intent.serial == id.serial && intent.status == status,
            "stale retirement intent or wrong resolution phase"
        );
        state.intents[id.slot] = None;
        state.live_intents -= 1;
        if status == IntentStatus::Quarantined {
            state.quarantined_intents -= 1;
        }
        Ok(())
    }

    /// Clear only this exact quarantined attempt, after explicit backend result
    /// reconciliation under the parent's physical-transition admission interlock.
    /// This cannot resolve a still-owned pending token, another registry's ID,
    /// or a newer attempt reusing the same intent cell. Constant cell work.
    #[cfg(test)]
    pub(crate) fn resolve_quarantined(
        &self,
        id: RetirementId,
        outcome: RetirementOutcome,
    ) -> Result<()> {
        self.finish(id, IntentStatus::Quarantined, outcome)
    }

    /// Inspect one bounded intent cell for recovery; no vector of pending work
    /// is constructed. Discovery grants no authority to resolve an uncertain
    /// backend outcome. Parent rediscovery/proof is still required.
    #[cfg(test)]
    pub(crate) fn quarantined_at(&self, slot: usize) -> Result<Option<(RetirementId, SourceKey)>> {
        let state = self.lock()?;
        let cell = state
            .intents
            .get(slot)
            .context("retirement intent slot out of bounds")?;
        Ok(cell
            .filter(|intent| intent.status == IntentStatus::Quarantined)
            .map(|intent| {
                (
                    RetirementId {
                        registry: self.0.id,
                        slot,
                        serial: intent.serial,
                    },
                    intent.key,
                )
            }))
    }

    pub(crate) fn usage(&self) -> Result<RegistryUsage> {
        let state = self.lock()?;
        Ok(RegistryUsage {
            lease_capacity: state.leases.len(),
            intent_capacity: state.intents.len(),
            live_leases: state.live_leases,
            live_intents: state.live_intents,
            quarantined_intents: state.quarantined_intents,
            max_scan_cells: state.leases.len() + state.intents.len(),
            cell_bytes: state.leases.capacity() * core::mem::size_of::<Option<LeaseCell>>()
                + state.intents.capacity() * core::mem::size_of::<Option<IntentCell>>(),
        })
    }
}

/// One independent lease cell. Deliberately not `Clone`: copying a guard must
/// reserve a separate cell and can fail. The physical key remains immutable.
#[derive(Debug)]
pub(crate) struct SourceLease {
    registry: SourceLeaseRegistry,
    slot: usize,
    serial: u64,
    key: SourceKey,
}

impl SourceLease {
    pub(crate) fn key(&self) -> SourceKey {
        self.key
    }

    /// Like initial acquire, call under the parent's admission interlock if the
    /// new guard also hands out a new user/permission view. No backend validation
    /// is inferred or performed by cloning this physical exclusion guard.
    #[cfg(test)]
    pub(crate) fn try_clone(&self) -> Result<Self> {
        self.registry.acquire(self.key)
    }
}

impl Drop for SourceLease {
    fn drop(&mut self) {
        // Recovering a poisoned lock here only releases our exact cell. New
        // operations still fail closed on poison. Never panic/allocate/do I/O.
        let mut state = self
            .registry
            .0
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if state
            .leases
            .get(self.slot)
            .and_then(Option::as_ref)
            .is_some_and(|cell| cell.serial == self.serial)
        {
            state.leases[self.slot] = None;
            state.live_leases -= 1;
        }
    }
}

/// Excludes an exact physical span while backend state is changing. Completion
/// is explicit; dropping on any unresolved path quarantines the cell in place.
#[derive(Debug)]
#[must_use = "an unresolved retirement token quarantines its source span"]
pub(crate) struct RetirementToken {
    registry: SourceLeaseRegistry,
    id: Option<RetirementId>,
    key: SourceKey,
}

impl RetirementToken {
    pub(crate) fn id(&self) -> RetirementId {
        self.id.expect("live retirement token")
    }
    #[cfg(test)]
    pub(crate) fn key(&self) -> SourceKey {
        self.key
    }

    pub(crate) fn finish_committed(mut self) -> Result<()> {
        self.registry.finish(
            self.id(),
            IntentStatus::Pending,
            RetirementOutcome::Committed,
        )?;
        self.id = None;
        Ok(())
    }

    pub(crate) fn finish_rejected(mut self) -> Result<()> {
        self.registry.finish(
            self.id(),
            IntentStatus::Pending,
            RetirementOutcome::Rejected,
        )?;
        self.id = None;
        Ok(())
    }
}

impl Drop for RetirementToken {
    fn drop(&mut self) {
        let Some(id) = self.id else {
            return;
        };
        let mut state = self
            .registry
            .0
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(intent) = state.intents.get_mut(id.slot).and_then(Option::as_mut) {
            if intent.serial == id.serial && intent.status == IntentStatus::Pending {
                intent.status = IntentStatus::Quarantined;
                state.quarantined_intents += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod execution_owner_lifetime_tests {
    use super::*;
    use crate::runtime::transaction::region_runtime::TransactionRegionRuntime;

    fn key() -> SourceKey {
        SourceKey {
            incarnation_high: 1,
            incarnation_low: 2,
            region: 0,
            chunk: 8,
            span_blocks: 1,
            generation: 3,
        }
    }

    #[test]
    fn source_lease_execution_owner_matches_runtime_and_survives_until_last_pin() -> Result<()> {
        let runtime = TransactionRegionRuntime::default();
        let owner = runtime.storage_execution_owner()?;
        assert!(Arc::ptr_eq(&owner, &runtime.storage_execution_owner()?));
        let weak = Arc::downgrade(&owner);
        let user = runtime.begin_user_transaction_region()?;
        // This unit checks lifetime and identity only. A SourceKey is provisional
        // metadata, not a fabricated claim on any actual physical backing.
        let pin = runtime.acquire_source_lease(key(), &user)?;
        let alias = pin.try_clone()?;
        assert!(Arc::ptr_eq(&owner, &pin.registry.0._execution_owner));
        assert!(Arc::ptr_eq(&owner, &alias.registry.0._execution_owner));
        drop(user);
        drop(owner);
        drop(runtime);
        assert!(
            weak.upgrade().is_some(),
            "pin must retain the runtime's owner"
        );
        drop(pin);
        assert!(
            weak.upgrade().is_some(),
            "cloned pin must retain the same owner"
        );
        drop(alias);
        assert!(
            weak.upgrade().is_none(),
            "last pin drop must release the owner"
        );
        Ok(())
    }

    #[test]
    fn source_lease_execution_owner_supplied_registry_and_standalone_registry_are_distinct()
    -> Result<()> {
        let owner = Arc::new(StorageExecutionOwner::new());
        let weak = Arc::downgrade(&owner);
        let registry = SourceLeaseRegistry::new_with_execution_owner(2, 1, owner.clone())?;
        let standalone = SourceLeaseRegistry::new(1, 1)?;
        assert!(Arc::ptr_eq(&owner, &registry.0._execution_owner));
        assert!(!Arc::ptr_eq(&owner, &standalone.0._execution_owner));
        let pin = registry.acquire(key())?;
        drop(registry);
        drop(owner);
        assert!(weak.upgrade().is_some());
        drop(pin);
        assert!(weak.upgrade().is_none());
        Ok(())
    }
}

#[cfg(test)]
impl SourceLeaseRegistry {
    /// Read-only counterpart of try_begin_retirement's refusal checks. Includes
    /// global capacity/serial exhaustion, not merely overlapping reader leases.
    /// Does not reserve a cell, change serials, or create/drop an intent.
    pub(crate) fn span_blocks_retirement_for_test(&self, key: SourceKey) -> Result<bool> {
        key.validate()?;
        let state = self.lock()?;
        Ok(state.next_serial == u64::MAX
            || state
                .leases
                .iter()
                .flatten()
                .any(|lease| lease.key.overlaps_validated(key))
            || state
                .intents
                .iter()
                .flatten()
                .any(|intent| intent.key.overlaps_validated(key))
            || state.intents.iter().all(Option::is_some))
    }
}

#[cfg(test)]
#[test]
fn protection_probe_covers_readers_intents_and_capacity_without_mutation() -> Result<()> {
    let registry = SourceLeaseRegistry::new(2, 1)?;
    let a = SourceKey {
        incarnation_high: 1,
        incarnation_low: 2,
        region: 0,
        chunk: 3,
        span_blocks: 2,
        generation: 1,
    };
    let b = SourceKey { chunk: 20, ..a };
    assert!(!registry.span_blocks_retirement_for_test(a)?);
    let lease = registry.acquire(a)?;
    assert!(registry.span_blocks_retirement_for_test(SourceKey { generation: 9, ..a })?);
    assert!(!registry.span_blocks_retirement_for_test(b)?);
    drop(lease);
    let token = registry.try_begin_retirement(a)?.unwrap();
    assert!(registry.span_blocks_retirement_for_test(a)?);
    assert!(
        registry.span_blocks_retirement_for_test(b)?,
        "full intent table blocks unrelated candidates too"
    );
    token.finish_rejected()?;
    assert!(!registry.span_blocks_retirement_for_test(a)?);
    assert!(!registry.span_blocks_retirement_for_test(b)?);
    Ok(())
}
