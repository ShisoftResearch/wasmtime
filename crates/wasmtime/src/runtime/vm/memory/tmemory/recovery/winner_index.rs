//! Winner iteration behind an index interface. Existing recovery still builds
//! its application winner vector; this adapter does not make that path bounded.
//! A persistent index can implement the same one-key lookup without a full set.

use super::*;

pub(crate) trait RecoveryWinnerIndex {
    /// Return the least logical id strictly after `after`, or the first if None.
    /// The backing index must bound the work of one lookup independently of the
    /// number of winners (e.g. a paged tree with a bounded page cache).
    fn next_after(&self, after: Option<u64>) -> Result<Option<RecoveryWinner>>;
}

impl RecoveryWinnerIndex for RecoveredRegion {
    fn next_after(&self, after: Option<u64>) -> Result<Option<RecoveryWinner>> {
        let i = after.map_or(0, |key| {
            self.winners.partition_point(|w| w.logical_id <= key)
        });
        Ok(self.winners.get(i).map(|w| RecoveryWinner {
            logical_id: w.logical_id,
            version: w.version,
            data_block: w.data_block,
            data_offset: w.data_offset,
        }))
    }
}

#[derive(Debug, Default)]
pub(crate) struct WinnerPageCursor {
    after: Option<u64>,
    exhausted: bool,
}

impl WinnerPageCursor {
    /// At most `budget` index lookups and callbacks, retaining only one winner.
    /// Callback errors leave that key unconsumed, so callbacks must be idempotent.
    pub(crate) fn step(
        &mut self,
        index: &dyn RecoveryWinnerIndex,
        budget: usize,
        visit: &mut dyn FnMut(RecoveryWinner) -> Result<()>,
    ) -> Result<bool> {
        ensure!(budget > 0, "winner page budget must be positive");
        if self.exhausted {
            return Ok(true);
        }
        for _ in 0..budget {
            let Some(winner) = index.next_after(self.after)? else {
                self.exhausted = true;
                break;
            };
            ensure!(
                self.after.is_none_or(|after| winner.logical_id > after),
                "winner index returned an unordered or duplicate key"
            );
            let key = winner.logical_id;
            visit(winner)?;
            self.after = Some(key);
        }
        Ok(self.exhausted)
    }
}
