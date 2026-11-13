//! Bounded receiver facts for a running Wasm mutator, never an address directory.
//! Facts cannot authorize reads after their actual segment guard has expired.
use super::*;
use crate::runtime::transaction::persist::direct_address::user_read::{
    DirectBorrowedView, DirectCollectiveFacts, DirectFrameFacts, DirectSelectedFacts,
    DirectSelectionKey, DirectUserAddressSpace,
};
use crate::runtime::transaction::region_runtime::UserTransactionRegionPermit;

const RECEIVER_CAPACITY: usize = 8;

#[derive(Debug)]
pub(crate) struct DirectMutatorState {
    enabled: bool,
    suppressed: bool,
    nonce: u64,
    workspace_revision: u64,
    restore_revision: u64,
    cache: DirectReceiverCache,
    #[cfg(test)]
    handoffs: u64,
}

impl Default for DirectMutatorState {
    fn default() -> Self {
        Self {
            enabled: false,
            suppressed: false,
            nonce: 0,
            workspace_revision: 0,
            restore_revision: 1,
            cache: DirectReceiverCache::default(),
            #[cfg(test)]
            handoffs: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active() -> TransactionState {
        let mut state = TransactionState::default();
        state.active = Some(TransactionId::from_raw(1));
        state.set_direct_mutator_enabled(true);
        state
    }

    #[test]
    fn borrowed_mutator_cache_does_not_restore_across_workspace_invalidation() -> Result<()> {
        let mut state = active();
        state.with_direct_receiver_cache(|state, cache, _| {
            cache.next_receiver = 7;
            state.bump_direct_mutator_workspace();
            Ok(())
        })?;
        let inner = state.direct_mutator.get_mut().unwrap();
        assert_eq!(inner.cache.next_receiver, 0);
        assert_eq!(inner.workspace_revision, 1);
        Ok(())
    }

    #[test]
    fn borrowed_mutator_clear_only_invalidation_cannot_restore_detached_facts() -> Result<()> {
        let mut state = active();
        state.with_direct_receiver_cache(|state, cache, _| {
            cache.next_receiver = 7;
            state.invalidate_direct_mutator();
            Ok(())
        })?;
        assert_eq!(
            state.direct_mutator.get_mut().unwrap().cache.next_receiver,
            0
        );
        Ok(())
    }

    #[test]
    fn borrowed_mutator_restore_revision_exhaustion_is_sticky() {
        let mut state = active();
        state.direct_mutator.get_mut().unwrap().restore_revision = u64::MAX;
        state.invalidate_direct_mutator();
        state.invalidate_direct_mutator();
        assert_eq!(state.direct_mutator.get_mut().unwrap().restore_revision, 0);
        assert!(state.direct_mutator_grant().unwrap().is_none());
    }

    #[test]
    fn borrowed_mutator_unwind_drops_detached_cache_without_poisoning_owner() {
        let mut state = active();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _: Result<()> = state.with_direct_receiver_cache(|state, cache, _| {
                cache.next_receiver = 7;
                state.suppress_direct_mutator();
                panic!("decoder unwind");
            });
        }));
        assert!(result.is_err());
        let inner = state.direct_mutator.get_mut().unwrap();
        assert!(inner.suppressed);
        assert_eq!(inner.cache.next_receiver, 0);
        assert!(inner.cache.segment.is_none());
    }
}

#[derive(Debug)]
pub(super) struct Receiver {
    pub(super) raw: u64,
    pub(super) frame: DirectFrameFacts,
    pub(super) selected: Option<DirectSelectedFacts>,
    pub(super) borrowed: Option<DirectBorrowedView>,
    pub(super) read_witness: Option<u64>,
}

#[derive(Debug, Default)]
pub(super) struct DirectReceiverCache {
    pub(super) segment: Option<DirectMutatorGrant>,
    pub(super) receivers: Vec<Receiver>,
    pub(super) next_receiver: usize,
}

impl DirectReceiverCache {
    /// Split fields allow cold insertion while independently borrowing the
    /// segment guard. No mapped byte borrow may remain active here.
    pub(super) fn insert_frame(
        receivers: &mut Vec<Receiver>,
        next: &mut usize,
        raw: u64,
        frame: DirectFrameFacts,
    ) {
        if let Some(receiver) = receivers.iter_mut().find(|r| r.raw == raw) {
            receiver.frame = frame;
            return;
        }
        let receiver = Receiver {
            raw,
            frame,
            selected: None,
            borrowed: None,
            read_witness: None,
        };
        if receivers.len() < RECEIVER_CAPACITY {
            receivers.push(receiver);
        } else {
            receivers[*next] = receiver;
            *next = (*next + 1) % RECEIVER_CAPACITY;
        }
    }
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
        // Every invalidation, including clear-only transitions while detached,
        // prevents restoration. Exhaustion permanently disables cached grants.
        if self.restore_revision != 0 {
            self.restore_revision = self.restore_revision.checked_add(1).unwrap_or(0);
        }
        // Discard every dependent capability before dropping admission.
        self.cache.receivers.clear();
        self.cache.next_receiver = 0;
        self.cache.segment = None;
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
        self.direct_mutator.lock().unwrap().cache.segment.is_some()
    }

    pub(crate) fn set_direct_mutator_enabled(&self, enabled: bool) -> bool {
        let mut state = self.direct_mutator_cache();
        let had_segment = state.cache.segment.is_some();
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
        let had_segment = state.cache.segment.is_some();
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
            || state.restore_revision == 0
            || self.active.is_none()
            || self.terminal_commit_active
        {
            return Ok(None);
        }
        if let Some(segment) = &state.cache.segment {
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
        state.cache.segment = Some(grant.clone());
        Ok(Some(grant))
    }

    pub(super) fn cached_frame(&self, raw: u64) -> Option<DirectFrameFacts> {
        self.direct_mutator_cache()
            .cache
            .receivers
            .iter()
            .find(|r| r.raw == raw)
            .map(|r| r.frame.clone())
    }

    pub(super) fn cache_frame(&self, raw: u64, frame: DirectFrameFacts) {
        let mut state = self.direct_mutator_cache();
        if state.cache.segment.is_none() {
            return;
        }
        let cache = &mut state.cache;
        DirectReceiverCache::insert_frame(
            &mut cache.receivers,
            &mut cache.next_receiver,
            raw,
            frame,
        );
    }

    pub(super) fn cached_selected(
        &self,
        raw: u64,
        key: DirectSelectionKey,
    ) -> Option<DirectSelectedFacts> {
        self.direct_mutator_cache()
            .cache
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
            .cache
            .receivers
            .iter_mut()
            .find(|r| r.raw == raw)
        {
            receiver.selected = Some(facts);
            receiver.borrowed = None;
            receiver.read_witness = None;
        }
    }

    pub(super) fn direct_selection_key(&self, version: u64) -> Result<DirectSelectionKey> {
        let transaction = self.active_transaction_required()?;
        let snapshot = self.direct_read_snapshot()?;
        Ok(DirectSelectionKey::new(
            transaction.0,
            snapshot,
            self.direct_mutator_cache().workspace_revision,
            version,
        ))
    }

    pub(super) fn direct_read_snapshot(&self) -> Result<u64> {
        self.ensure_active()?;
        #[cfg(feature = "transaction-mvcc")]
        {
            let snapshot = self
                .visibility_snapshot
                .as_ref()
                .context("active transaction is missing a visibility snapshot")?;
            Ok(SelectedTransactionVisibility::snapshot_timestamp(snapshot))
        }
        #[cfg(not(feature = "transaction-mvcc"))]
        {
            Ok(u64::MAX)
        }
    }

    pub(super) fn cache_borrowed(
        &mut self,
        raw: u64,
        view: DirectBorrowedView,
        witness: Option<u64>,
    ) {
        if let Some(receiver) = self
            .direct_mutator
            .get_mut()
            .expect("direct mutator cache poisoned")
            .cache
            .receivers
            .iter_mut()
            .find(|r| r.raw == raw)
        {
            receiver.borrowed = Some(view);
            receiver.read_witness = witness;
        }
    }

    /// Exclusive State ownership makes this cache thread-local to the operation.
    /// Keep authoritative context outside the detached cache: an invalidation
    /// during decoding must not be undone by restoring an older cache owner.
    pub(super) fn with_direct_receiver_cache<T>(
        &mut self,
        f: impl FnOnce(&mut Self, &mut DirectReceiverCache, u64) -> Result<T>,
    ) -> Result<T> {
        let transaction = self.active;
        let state = self
            .direct_mutator
            .get_mut()
            .expect("direct mutator cache poisoned");
        let nonce = state.nonce;
        let workspace = state.workspace_revision;
        let restore = state.restore_revision;
        let mut cache = core::mem::take(&mut state.cache);
        // On unwind cache/guard drop locally; State retains an empty cache.
        let result = f(self, &mut cache, workspace);
        let state = self
            .direct_mutator
            .get_mut()
            .expect("direct mutator cache poisoned");
        if result.is_ok()
            && state.enabled
            && !state.suppressed
            && state.nonce == nonce
            && state.workspace_revision == workspace
            && restore != 0
            && state.restore_revision == restore
            && self.active == transaction
            && !self.terminal_commit_active
            && state.cache.segment.is_none()
            && state.cache.receivers.is_empty()
        {
            state.cache = cache;
        }
        result
    }

    /// Mutable cast/permission helpers reuse admitted identity without allocating
    /// a session or taking the cache mutex. Unadmitted references remain cold.
    pub(super) fn cached_direct_identity(&mut self, raw: u64) -> Result<Option<ObjectId>> {
        let Ok(super::super::direct_address::DirectRef::Persistent(reference)) =
            super::super::direct_address::DirectRef::decode(raw)
        else {
            return Ok(None);
        };
        self.with_direct_receiver_cache(|_state, cache, _workspace| {
            let Some(grant) = &cache.segment else {
                return Ok(None);
            };
            let Some(receiver) = cache.receivers.iter().find(|r| r.raw == raw) else {
                return Ok(None);
            };
            Ok(Some(receiver.frame.checked_identity(
                &grant.collective,
                &grant.guard,
                grant.nonce,
                reference,
            )?))
        })
    }
}
