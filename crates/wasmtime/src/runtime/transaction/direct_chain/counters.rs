//! Rule B's counters (`DirectChainCounters`), kept by the direct-chain
//! registry (`DirectChain`), and the fact that selects them (`RULE_B`).

use super::super::addressing::{Addressing, SelectedAddressing};
use core::sync::atomic::{AtomicU64, Ordering};

/// Rule B (design 2026-11-20, Phase 3c notes) applies in the selected build:
/// its addressing keeps physical version chains
/// (`Addressing::OUT_OF_PLACE_HISTORY_IN_RECORDS`, offsets), whose roots in
/// the direct-chain registry are the durable births of promotions. Every
/// logging scheme then applies it (an aborted publication's births are
/// forgotten, recovery drops orphan births), so every scheme counts it in
/// [`DirectChainCounters`]. The object table resolves identities and keeps no
/// chains: no rule B, no counters.
pub(crate) const RULE_B: bool = <SelectedAddressing as Addressing>::OUT_OF_PLACE_HISTORY_IN_RECORDS;

/// Counter words of [`DirectChainCounters`]: one cache line (eight words,
/// two of them used) where rule B applies, none elsewhere. A whole line
/// moves every later field of the region runtime by a whole line, so their
/// offsets modulo the line stay those of a build without the counters.
/// Measured (Selene, Zero offset, `scalar_precast`): two words, a 16-byte
/// shift of the runtime's later fields, cost 4.7-5.9% although they are
/// never written there (an unused 16-byte field on the base did the same);
/// a whole line, +1.9% (design 2026-11-20, 2026-11-23 notes).
const RULE_B_SLOTS: usize = if RULE_B { 8 } else { 0 };
pub(super) const ABORTED_BIRTHS_FORGOTTEN: usize = 0;
pub(super) const ORPHAN_BIRTHS_DROPPED: usize = 1;

/// Rule B's counters, kept by the direct-chain registry of the region
/// runtime in every logging scheme (the benchmark reports carry them in
/// `metrics.in_place`): running totals of
///
/// - `aborted_births_forgotten`: births of an aborted publication that the
///   registry forgot in-process (`DirectChain::forget_aborted_births`, the
///   abort path);
/// - `orphan_births_dropped`: orphan births that scan recovery dropped from
///   the recovered topology (`direct_chain_recovery`'s count, which the
///   offsets' recovery staging adds when it installs the recovered chain,
///   `DirectChain::count_orphan_births_dropped`).
///
/// Neither runs on a commit's path. Relaxed: each is a statistic read by
/// `DirectChain::counters`, ordered with nothing. Zero-sized where rule B
/// does not apply ([`RULE_B`]), so those builds count nothing and keep their
/// layout; one cache line where it applies (`RULE_B_SLOTS`).
#[derive(Debug, Default)]
pub(crate) struct DirectChainCounters([AtomicU64; RULE_B_SLOTS]);

impl DirectChainCounters {
    #[inline]
    pub(super) fn add(&self, slot: usize, count: u64) {
        if let Some(cell) = self.0.get(slot) {
            cell.fetch_add(count, Ordering::Relaxed);
        }
    }

    #[cfg(test)]
    pub(super) fn load(&self, slot: usize) -> u64 {
        self.0
            .get(slot)
            .map_or(0, |cell| cell.load(Ordering::Relaxed))
    }
}

/// A snapshot of [`DirectChainCounters`] (`DirectChain::counters`).
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct DirectChainCountersSnapshot {
    pub(crate) aborted_births_forgotten: u64,
    pub(crate) orphan_births_dropped: u64,
}

#[cfg(test)]
impl DirectChainCountersSnapshot {
    /// Every counter by name (benchmark reports; all running totals).
    pub(crate) fn fields(&self) -> alloc::vec::Vec<(&'static str, u64)> {
        alloc::vec![
            ("aborted_births_forgotten", self.aborted_births_forgotten),
            ("orphan_births_dropped", self.orphan_births_dropped),
        ]
    }
}
