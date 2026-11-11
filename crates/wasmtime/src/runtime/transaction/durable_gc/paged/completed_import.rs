use super::*;

impl PagedDurableGc {
    /// Import a externally proven, fully scanned E identity. Partial imports
    /// remain in Roots and carry no reclamation authority. Re-import after
    /// recovery is idempotent, including when a previous batch acknowledged.
    pub(crate) fn import_completed_mark(
        &mut self,
        store: &mut impl GcPageStore,
        id: u64,
    ) -> Result<()> {
        self.ready()?;
        ensure!(
            !self.needs_flush()
                && self.working.phase == GcPhase::Roots
                && self.working.pending == 0,
            "completed GC import requires an open, incomplete checkpoint"
        );
        let result = (|| {
            let mut entry = self.entry(store, id)?;
            if !entry.seen() {
                let discovered = add(self.working.discovered, 1)?;
                entry.flags = SEEN | DONE;
                self.install(store, id, entry)?;
                self.working.discovered = discovered;
            }
            self.working.work = add(self.working.work, 1)?;
            self.changed = true;
            Ok(())
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    /// Only called after tracing finished and the complete result was
    /// imported. The next acknowledged flush establishes completed E.
    pub(crate) fn finish_completed_import(
        &mut self,
        root_count: u64,
        mark_count: u64,
    ) -> Result<()> {
        self.ready()?;
        ensure!(
            self.flush.is_none()
                && self.working.phase == GcPhase::Roots
                && self.working.pending == 0
                && self.working.discovered == mark_count,
            "completed GC mark coverage differs from its complete trace"
        );
        self.working.root_cursor = root_count;
        self.working.phase = GcPhase::Marked;
        self.changed = true;
        Ok(())
    }
}
