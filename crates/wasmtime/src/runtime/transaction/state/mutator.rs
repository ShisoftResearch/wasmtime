//! Shared execution boundaries for compile-selected transactional readers.
use super::*;

impl<A: super::super::MutatorAddressing> TransactionStateG<A> {
    #[inline]
    pub(crate) fn set_mutator_enabled(&self, enabled: bool) -> bool {
        crate::runtime::transaction::read_cost_event!(MutatorEnable, u64::from(enabled));
        crate::runtime::transaction::read_cost_event!(MutatorDisable, u64::from(!enabled));
        A::set_mutator_enabled(self, enabled)
    }

    #[inline]
    pub(crate) fn suppress_mutator(&self) {
        A::suppress_mutator(self)
    }

    #[inline]
    pub(crate) fn suspend_mutator_segment(&self) -> Result<bool> {
        A::suspend_mutator_segment(self)
    }

    /// True when the poll boundary kept an admitted segment in place. Table
    /// addressing keeps its release/reacquire handoff unchanged.
    #[inline]
    pub(crate) fn retain_mutator_segment_at_poll(&self) -> bool {
        A::retain_mutator_segment_at_poll(self)
    }

    #[inline]
    pub(crate) fn resume_mutator_segment(&self) -> Result<()> {
        A::resume_mutator_segment(self)
    }

    #[inline]
    pub(super) fn invalidate_mutator(&self) {
        A::invalidate_mutator(self)
    }

    #[inline]
    pub(super) fn bump_mutator_workspace(&self) {
        A::bump_mutator_workspace(self)
    }

    #[inline]
    pub(super) fn reset_mutator_workspace(&self) {
        A::reset_mutator_workspace(self)
    }

    #[cfg(test)]
    pub(crate) fn mutator_segment_active_for_test(&self) -> bool {
        A::mutator_segment_active_for_test(self)
    }

    #[cfg(test)]
    pub(crate) fn mutator_handoffs_for_test(&self) -> u64 {
        A::mutator_handoffs_for_test(self)
    }
}
