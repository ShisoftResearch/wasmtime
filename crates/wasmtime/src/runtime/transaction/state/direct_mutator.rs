//! Bounded receiver facts for a running Wasm mutator, never an address directory.
//! Facts cannot authorize reads after their actual segment guard has expired.
use super::*;
use crate::runtime::transaction::persist::direct_address::user_read::{
    DirectCollectiveFacts, DirectFrameFacts, DirectSelectedFacts, DirectSelectionKey,
    DirectUserAddressSpace,
};
use crate::runtime::transaction::region_runtime::UserTransactionRegionPermit;

const RECEIVER_CAPACITY: usize = 8;

#[derive(Debug, Default)]
pub(crate) struct DirectMutatorState {
    enabled: bool,
    suppressed: bool,
    nonce: u64,
    workspace_revision: u64,
    segment: Option<DirectMutatorGrant>,
    receivers: Vec<Receiver>,
    next_receiver: usize,
    #[cfg(test)]
    handoffs: u64,
}

#[derive(Debug)]
struct Receiver {
    raw: u64,
    frame: DirectFrameFacts,
    selected: Option<DirectSelectedFacts>,
}

#[derive(Clone, Debug)]
pub(super) struct DirectMutatorGrant {
    pub(super) space: DirectUserAddressSpace,
    pub(super) guard: Arc<UserTransactionRegionPermit>,
    pub(super) collective: DirectCollectiveFacts,
    pub(super) nonce: u64,
}

impl DirectMutatorState {
    fn clear(&mut self) {
        // Discard every dependent capability before dropping admission.
        self.receivers.clear();
        self.next_receiver = 0;
        self.segment = None;
    }
}

impl TransactionState {
    fn direct_mutator_cache(&self) -> std::sync::MutexGuard<'_, DirectMutatorState> {
        self.direct_mutator
            .lock()
            .expect("direct mutator cache poisoned")
    }

    #[cfg(test)]
    pub(crate) fn direct_mutator_handoffs_for_test(&self) -> u64 {
        self.direct_mutator.lock().unwrap().handoffs
    }

    #[cfg(test)]
    pub(crate) fn direct_mutator_segment_active_for_test(&self) -> bool {
        self.direct_mutator.lock().unwrap().segment.is_some()
    }

    pub(crate) fn set_direct_mutator_enabled(&self, enabled: bool) -> bool {
        let mut state = self.direct_mutator_cache();
        let had_segment = state.segment.is_some();
        state.clear();
        state.enabled = enabled;
        had_segment
    }

    pub(crate) fn suppress_direct_mutator(&self) {
        let mut state = self.direct_mutator_cache();
        state.clear();
        state.suppressed = true;
    }

    pub(crate) fn suspend_direct_mutator_segment(&self) -> Result<bool> {
        let mut state = self.direct_mutator_cache();
        let had_segment = state.segment.is_some();
        #[cfg(test)]
        if had_segment {
            state.handoffs += 1;
        }
        state.clear();
        Ok(had_segment)
    }

    pub(crate) fn resume_direct_mutator_segment(&self) -> Result<()> {
        // Called only at the independent no-argument poll, before Wasm resumes.
        let _ = self.direct_mutator_grant()?;
        Ok(())
    }

    pub(super) fn invalidate_direct_mutator(&self) {
        self.direct_mutator_cache().clear();
    }

    pub(super) fn reset_direct_mutator_workspace(&self) {
        self.bump_direct_mutator_workspace();
        self.direct_mutator_cache().suppressed = false;
    }

    pub(super) fn bump_direct_mutator_workspace(&self) {
        let mut state = self.direct_mutator_cache();
        state.clear();
        // No capabilities survive this change, so wrap cannot create reuse.
        state.workspace_revision = state.workspace_revision.wrapping_add(1);
    }

    pub(super) fn direct_mutator_grant(&self) -> Result<Option<DirectMutatorGrant>> {
        let mut state = self.direct_mutator_cache();
        if !state.enabled
            || state.suppressed
            || self.active.is_none()
            || self.terminal_commit_active
        {
            return Ok(None);
        }
        if let Some(segment) = &state.segment {
            return Ok(Some(segment.clone()));
        }
        let Some(runtime) = self.shared_region_runtime.as_ref() else {
            return Ok(None);
        };
        let guard = Arc::new(runtime.begin_user_transaction_region()?);
        let space = self
            .durable_log
            .direct_user_address_space(runtime.clone())?;
        state.nonce = state
            .nonce
            .checked_add(1)
            .context("direct mutator segment exhausted")?;
        let Some(collective) = space.begin_collective(&guard, state.nonce)? else {
            return Ok(None);
        };
        let grant = DirectMutatorGrant {
            space,
            guard,
            collective,
            nonce: state.nonce,
        };
        state.segment = Some(grant.clone());
        Ok(Some(grant))
    }

    pub(super) fn cached_frame(&self, raw: u64) -> Option<DirectFrameFacts> {
        self.direct_mutator_cache()
            .receivers
            .iter()
            .find(|r| r.raw == raw)
            .map(|r| r.frame.clone())
    }

    pub(super) fn cache_frame(&self, raw: u64, frame: DirectFrameFacts) {
        let mut state = self.direct_mutator_cache();
        if state.segment.is_none() {
            return;
        }
        if let Some(receiver) = state.receivers.iter_mut().find(|r| r.raw == raw) {
            receiver.frame = frame;
            return;
        }
        let receiver = Receiver {
            raw,
            frame,
            selected: None,
        };
        if state.receivers.len() < RECEIVER_CAPACITY {
            state.receivers.push(receiver);
        } else {
            let index = state.next_receiver;
            state.receivers[index] = receiver;
            state.next_receiver = (index + 1) % RECEIVER_CAPACITY;
        }
    }

    pub(super) fn cached_selected(
        &self,
        raw: u64,
        key: DirectSelectionKey,
    ) -> Option<DirectSelectedFacts> {
        self.direct_mutator_cache()
            .receivers
            .iter()
            .find(|r| r.raw == raw)
            .and_then(|r| r.selected.as_ref())
            .filter(|s| s.key() == key)
            .cloned()
    }

    pub(super) fn cache_selected(
        &self,
        raw: u64,
        key: DirectSelectionKey,
        facts: DirectSelectedFacts,
    ) {
        debug_assert_eq!(facts.key(), key);
        if let Some(receiver) = self
            .direct_mutator_cache()
            .receivers
            .iter_mut()
            .find(|r| r.raw == raw)
        {
            receiver.selected = Some(facts);
        }
    }

    pub(super) fn direct_selection_key(&self, version: u64) -> Result<DirectSelectionKey> {
        let transaction = self.active_transaction_required()?;
        let context = self.active_visibility_read_context()?;
        #[cfg(feature = "transaction-mvcc")]
        let snapshot = context.snapshot;
        #[cfg(not(feature = "transaction-mvcc"))]
        let snapshot = {
            let _ = context;
            u64::MAX
        };
        Ok(DirectSelectionKey::new(
            transaction.0,
            snapshot,
            self.direct_mutator_cache().workspace_revision,
            version,
        ))
    }
}
