//! Shared execution boundaries for compile-selected transactional readers.
use super::*;

// `TransactionComponents::Addressing` is bounded by `MutatorAddressing`, so
// every bundle's mode has these hooks.
impl<K: TransactionComponents> TransactionStateG<K> {
    #[inline]
    pub(crate) fn set_mutator_enabled(&self, enabled: bool) -> bool {
        crate::runtime::transaction::read_cost_event!(MutatorEnable, u64::from(enabled));
        crate::runtime::transaction::read_cost_event!(MutatorDisable, u64::from(!enabled));
        K::Addressing::set_mutator_enabled(self, enabled)
    }

    #[inline]
    pub(crate) fn suppress_mutator(&self) {
        K::Addressing::suppress_mutator(self)
    }

    #[inline]
    pub(crate) fn suspend_mutator_segment(&self) -> Result<bool> {
        K::Addressing::suspend_mutator_segment(self)
    }

    /// True when the poll boundary kept an admitted segment in place. Table
    /// addressing keeps its release/reacquire handoff unchanged.
    #[inline]
    pub(crate) fn retain_mutator_segment_at_poll(&self) -> bool {
        K::Addressing::retain_mutator_segment_at_poll(self)
    }

    #[inline]
    pub(crate) fn resume_mutator_segment(&self) -> Result<()> {
        K::Addressing::resume_mutator_segment(self)
    }

    #[inline]
    pub(super) fn invalidate_mutator(&self) {
        K::Addressing::invalidate_mutator(self)
    }

    #[inline]
    pub(super) fn bump_mutator_workspace(&self) {
        K::Addressing::bump_mutator_workspace(self)
    }

    #[inline]
    pub(super) fn reset_mutator_workspace(&self) {
        K::Addressing::reset_mutator_workspace(self)
    }

    #[cfg(test)]
    pub(crate) fn mutator_segment_active_for_test(&self) -> bool {
        K::Addressing::mutator_segment_active_for_test(self)
    }

    #[cfg(test)]
    pub(crate) fn mutator_handoffs_for_test(&self) -> u64 {
        K::Addressing::mutator_handoffs_for_test(self)
    }
}
