//! Per-object direct-chain publication gates (2026-11-28,
//! `docs/shisoft/2026-11-28-zero-offset-gate.md`; model
//! `docs/shisoft/offset-forward-chain-model/write-set/`).
//!
//! The direct-chain publication gate is a reader-writer pair. A commit that
//! only appends versions to existing objects' chains (no birth, no
//! local-handle relocation, no root change) holds it shared and takes one
//! gate per written object, so commits of disjoint objects publish in
//! parallel. Every other chain publication holds it exclusively, which
//! excludes every per-object holder. Both forms keep a user region permit,
//! so persistent GC, moving GC, checkpoint and recovery installation, which
//! all require `user_commits() == 0`, still exclude every holder.
//!
//! What one object's gate orders: the tail chosen for the object's new
//! record and the install of its forward cell (`NoFork`), and the chain
//! timestamp reserved under it, so the writers of one object reserve in
//! chain order (`ChainOrder`). Timestamps are unique by reservation
//! (`DirectChain::reserve_timestamp`, the MVCC coordinator), not by the gate.
//!
//! Lock order: `gc_state` (shared entry, released before the shards), then
//! the object shards in ascending object order, each released before the
//! next is taken unless its object is taken; a holder takes all its gates
//! before certification and timestamp reservation and never waits for a gate
//! again, so gate waits form no cycle.
use super::*;

const SHARDS: usize = 64;

/// Which objects hold a gate, sharded by object so unrelated commits rarely
/// share a mutex.
#[derive(Debug)]
pub(super) struct DirectObjectGates {
    shards: Box<[GateShard]>,
    /// Mirror of `GcCoordinationState::direct_chain_recovery_required`, read
    /// by object-gate waiters, which hold only their shard's mutex. Written
    /// under `gc_state`; quarantine sets it before waking every shard.
    recovery_required: AtomicBool,
    #[cfg(test)]
    waiting: Mutex<Option<std::sync::mpsc::Sender<ObjectId>>>,
}

#[derive(Debug, Default)]
struct GateShard {
    held: Mutex<Vec<ObjectId>>,
    released: Condvar,
}

impl Default for DirectObjectGates {
    fn default() -> Self {
        Self {
            shards: (0..SHARDS).map(|_| GateShard::default()).collect(),
            recovery_required: AtomicBool::new(false),
            #[cfg(test)]
            waiting: Mutex::new(None),
        }
    }
}

fn shard_of(object: ObjectId) -> usize {
    // Fibonacci hashing: consecutive object indices spread over the shards.
    (object.object_index.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as usize % SHARDS
}

impl DirectObjectGates {
    pub(super) fn set_recovery_required(&self, required: bool) {
        self.recovery_required.store(required, Ordering::SeqCst);
        if required {
            // A waiter checks the flag under its shard mutex before it
            // sleeps; taking each mutex here orders the notification after
            // that check, so no waiter misses it.
            for shard in self.shards.iter() {
                let _held = shard.held.lock().unwrap_or_else(|e| e.into_inner());
                shard.released.notify_all();
            }
        }
    }

    fn acquire(&self, object: ObjectId) -> Result<()> {
        let shard = &self.shards[shard_of(object)];
        let mut held = shard
            .held
            .lock()
            .map_err(|_| crate::format_err!("direct object gate is poisoned"))?;
        loop {
            ensure!(
                !self.recovery_required.load(Ordering::SeqCst),
                "direct publication requires storage recovery"
            );
            if !held.contains(&object) {
                held.push(object);
                return Ok(());
            }
            #[cfg(test)]
            if let Some(waiting) = self.waiting.lock().unwrap().take() {
                let _ = waiting.send(object);
            }
            held = shard
                .released
                .wait(held)
                .map_err(|_| crate::format_err!("direct object gate is poisoned"))?;
        }
    }

    fn release(&self, object: ObjectId) {
        let shard = &self.shards[shard_of(object)];
        let mut held = shard.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = held.iter().position(|&o| o == object) {
            held.swap_remove(index);
        }
        drop(held);
        shard.released.notify_all();
    }

    #[cfg(test)]
    pub(super) fn held_for_test(&self, object: ObjectId) -> bool {
        self.shards[shard_of(object)]
            .held
            .lock()
            .unwrap()
            .contains(&object)
    }
}

impl TransactionRegionRuntime {
    /// Take the gates of `objects` (deduplicated and taken in ascending
    /// order) under a shared hold of the region-wide gate, with a user region
    /// permit. Waits while an exclusive owner holds or waits for the
    /// region-wide gate (exclusive owners are not starved), and for each
    /// object while another commit holds its gate. Fails when storage needs
    /// recovery.
    pub(crate) fn begin_direct_object_publication(
        &self,
        objects: &[ObjectId],
    ) -> Result<DirectChainPublicationGuard> {
        ensure!(
            !objects.is_empty(),
            "a per-object publication names its written objects"
        );
        let mut objects = objects.to_vec();
        objects.sort_unstable();
        objects.dedup();
        let user = self.begin_user_transaction_region()?;
        #[cfg(test)]
        crate::runtime::transaction::cost_probe::mark("dc.gate_permit");
        {
            let _timed =
                crate::runtime::vm::block_region::wait_timer::Timed::new("w_direct_chain_gate");
            let mut state = self.lock_gc_state()?;
            while state.direct_chain_publication_active || state.direct_chain_exclusive_waiting > 0
            {
                ensure!(
                    !state.direct_chain_recovery_required,
                    "direct publication requires storage recovery"
                );
                state = state
                    .wait(&self.0.direct_chain_publication_changed)
                    .context("direct publication gate is poisoned")?;
            }
            ensure!(
                !state.direct_chain_recovery_required,
                "direct publication requires storage recovery"
            );
            state.direct_chain_shared_holders += 1;
            #[cfg(test)]
            {
                state.direct_chain_gate_counts.objects += 1;
                state.direct_chain_gate_counts.max_shared = state
                    .direct_chain_gate_counts
                    .max_shared
                    .max(state.direct_chain_shared_holders);
            }
        }
        // From here the guard owns the shared hold; its drop releases the
        // gates taken so far if a later one fails.
        let mut guard = DirectChainPublicationGuard {
            runtime: self.clone(),
            objects: Some(Vec::with_capacity(objects.len())),
            _relocation: None,
            _user: user,
        };
        {
            let _timed =
                crate::runtime::vm::block_region::wait_timer::Timed::new("w_direct_object_gate");
            for object in objects {
                self.0.direct_object_gates.acquire(object)?;
                guard.objects.as_mut().unwrap().push(object);
            }
        }
        #[cfg(test)]
        crate::runtime::transaction::cost_probe::mark("dc.gate_wait");
        Ok(guard)
    }

    /// Release a per-object holder: its gates, then its shared hold.
    pub(super) fn end_direct_object_publication(&self, objects: &[ObjectId]) {
        for &object in objects {
            self.0.direct_object_gates.release(object);
        }
        if let Ok(mut state) = self.0.gc_state.lock() {
            state.direct_chain_shared_holders -= 1;
            if state.direct_chain_shared_holders == 0 {
                self.0.direct_chain_publication_changed.notify_all();
            }
        }
    }

    /// (exclusive acquisitions, per-object acquisitions, most shared holders
    /// at once) since the runtime was created.
    #[cfg(test)]
    pub(crate) fn direct_chain_gate_counts_for_test(&self) -> Result<(u64, u64, u64)> {
        let state = self.lock_gc_state()?;
        let counts = state.direct_chain_gate_counts;
        Ok((counts.exclusive, counts.objects, counts.max_shared))
    }

    #[cfg(test)]
    pub(crate) fn set_direct_object_gate_waiting_for_test(
        &self,
        waiting: std::sync::mpsc::Sender<ObjectId>,
    ) {
        *self.0.direct_object_gates.waiting.lock().unwrap() = Some(waiting);
    }

    #[cfg(test)]
    pub(crate) fn direct_object_gate_held_for_test(&self, object: ObjectId) -> bool {
        self.0.direct_object_gates.held_for_test(object)
    }
}

/// Test-only counts of gate acquisitions (`direct_chain_gate_counts_for_test`).
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct DirectChainGateCounts {
    pub(super) exclusive: u64,
    pub(super) objects: u64,
    pub(super) max_shared: u64,
}

// The guard's `Drop` (which releases the gates) is offset-only, as the
// region-wide gate's always was.
#[cfg(all(test, feature = "transaction-address-offset"))]
#[path = "direct_object_gate_tests.rs"]
mod tests;
