//! Shared execution boundaries for compile-selected transactional readers.
use super::*;

impl TransactionState {
    pub(crate) fn set_mutator_enabled(&self, enabled: bool) -> bool {
        crate::runtime::transaction::read_cost_event!(MutatorEnable, u64::from(enabled));
        crate::runtime::transaction::read_cost_event!(MutatorDisable, u64::from(!enabled));
        #[cfg(feature = "transaction-address-offset")]
        return self.set_direct_mutator_enabled(enabled);
        #[cfg(not(feature = "transaction-address-offset"))]
        return self.table_set_mutator_enabled(enabled);
    }

    pub(crate) fn suppress_mutator(&self) {
        #[cfg(feature = "transaction-address-offset")]
        self.suppress_direct_mutator();
        #[cfg(not(feature = "transaction-address-offset"))]
        self.table_suppress_mutator();
    }

    pub(crate) fn suspend_mutator_segment(&self) -> Result<bool> {
        #[cfg(feature = "transaction-address-offset")]
        return self.suspend_direct_mutator_segment();
        #[cfg(not(feature = "transaction-address-offset"))]
        return self.table_suspend_mutator_segment();
    }

    /// True when the poll boundary kept an admitted segment in place. Table
    /// addressing keeps its release/reacquire handoff unchanged.
    pub(crate) fn retain_mutator_segment_at_poll(&self) -> bool {
        #[cfg(feature = "transaction-address-offset")]
        return self.retain_direct_mutator_segment_at_poll();
        #[cfg(not(feature = "transaction-address-offset"))]
        return false;
    }

    pub(crate) fn resume_mutator_segment(&self) -> Result<()> {
        #[cfg(feature = "transaction-address-offset")]
        return self.resume_direct_mutator_segment();
        #[cfg(not(feature = "transaction-address-offset"))]
        return self.table_resume_mutator_segment();
    }

    pub(super) fn invalidate_mutator(&self) {
        #[cfg(feature = "transaction-address-offset")]
        self.invalidate_direct_mutator();
        #[cfg(not(feature = "transaction-address-offset"))]
        self.table_invalidate_mutator();
    }

    pub(super) fn bump_mutator_workspace(&self) {
        #[cfg(feature = "transaction-address-offset")]
        self.bump_direct_mutator_workspace();
        #[cfg(not(feature = "transaction-address-offset"))]
        self.table_bump_mutator_workspace();
    }

    pub(super) fn reset_mutator_workspace(&self) {
        #[cfg(feature = "transaction-address-offset")]
        self.reset_direct_mutator_workspace();
        #[cfg(not(feature = "transaction-address-offset"))]
        self.table_reset_mutator_workspace();
    }

    #[cfg(test)]
    pub(crate) fn mutator_segment_active_for_test(&self) -> bool {
        #[cfg(feature = "transaction-address-offset")]
        return self.direct_mutator_segment_active_for_test();
        #[cfg(not(feature = "transaction-address-offset"))]
        return self.table_mutator_segment_active_for_test();
    }

    #[cfg(test)]
    pub(crate) fn mutator_handoffs_for_test(&self) -> u64 {
        #[cfg(feature = "transaction-address-offset")]
        return self.direct_mutator_handoffs_for_test();
        #[cfg(not(feature = "transaction-address-offset"))]
        return self.table_mutator_handoffs_for_test();
    }
}
