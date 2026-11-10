use super::*;

impl PagedDurableGc {
    pub(super) fn discover(
        &mut self,
        store: &mut impl GcPageStore,
        id: u64,
        root: bool,
    ) -> Result<()> {
        let mut e = self.entry(store, id)?;
        if !e.seen() {
            self.working.discovered = add(self.working.discovered, 1)?;
            self.working.pending = add(self.working.pending, 1)?;
        }
        let flags = e.flags | SEEN | if root { ROOT } else { 0 };
        if e.flags != flags {
            e.flags = flags;
            self.install(store, id, e)?;
        }
        Ok(())
    }

    /// One pending lookup, merging the current dirty overlay overrides.
    pub fn next_pending(&mut self, store: &mut impl GcPageStore) -> Result<Option<u64>> {
        self.ready()?;
        ensure!(self.flush.is_none(), "GC checkpoint freezes pending lookup");
        let local = self.dirty.iter().filter_map(|p| p.first(0, true)).min();
        let mut key = 0;
        let durable = loop {
            let Some((found, link)) = seek(store, self.committed.root, key, true)? else {
                break None;
            };
            if self.dirty_slot(found).is_none() {
                let leaf = read_leaf(store, link, found)?;
                break leaf.first(0, true);
            }
            if found == MAX_KEY {
                break None;
            }
            key = found + 1;
        };
        Ok(match (local, durable) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        })
    }

    pub fn slice<G: GcGraph>(
        &mut self,
        graph: &mut G,
        store: &mut impl GcPageStore,
        budget: SliceBudget,
    ) -> Result<SliceReport>
    where
        G::Error: fmt::Display,
    {
        self.ready()?;
        ensure!(self.flush.is_none(), "GC checkpoint freezes scanning");
        let result = self.slice_inner(graph, store, budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn slice_inner<G: GcGraph>(
        &mut self,
        graph: &mut G,
        store: &mut impl GcPageStore,
        budget: SliceBudget,
    ) -> Result<SliceReport>
    where
        G::Error: fmt::Display,
    {
        let mut used = SliceReport::default();
        while used.edges < budget.edges && used.bytes < budget.bytes && used.work < budget.work {
            if self.working.phase == GcPhase::Marked || self.complete() {
                break;
            }
            let roots = self.working.phase == GcPhase::Roots;
            let source = if roots {
                None
            } else {
                self.next_pending(store)?
            };
            if !roots && source.is_none() {
                ensure!(self.working.pending == 0, "GC pending summary lost work");
                self.working.phase = GcPhase::Marked;
                self.changed = true;
                break;
            }
            // Reserve before the graph callback; never advance a source past a
            // discovery that cannot fit. Index paths live in separate fixed scratch.
            let source_pages =
                usize::from(source.is_some_and(|id| self.dirty_slot(id >> 8).is_none()));
            if self
                .config
                .max_dirty_pages
                .is_some_and(|limit| self.dirty.len() + source_pages + 1 > limit)
            {
                break;
            }
            let remaining = self.config.max_batch_work - (self.working.work - self.committed.work);
            if remaining == 0 {
                break;
            }
            let rb = ReadBudget {
                bytes: budget.bytes - used.bytes,
                work: (budget.work - used.work).min(remaining),
            };
            let previous = match source {
                Some(id) => self.entry(store, id)?.cursor,
                None => self.working.root_cursor,
            };
            let read = match source {
                Some(id) => graph.edge_at(self.working.view, id, previous, rb),
                None => graph.root_at(self.working.view, previous, rb),
            }
            .map_err(|e| crate::format_err!("paged GC graph: {e}"))?;
            let (bytes, work) = match read {
                ScanRead::Yield => {
                    used.read_yielded = true;
                    break;
                }
                ScanRead::Item {
                    bytes,
                    work,
                    next_cursor,
                    ..
                } => {
                    ensure!(next_cursor > previous, "GC graph cursor did not advance");
                    (bytes, work)
                }
                ScanRead::End { bytes, work } => (bytes, work),
            };
            ensure!(
                bytes <= rb.bytes && work > 0 && work <= rb.work,
                "GC graph exceeded budget"
            );
            match read {
                ScanRead::Item {
                    target,
                    next_cursor,
                    ..
                } => {
                    if let Some(id) = target {
                        self.discover(store, id, roots)?;
                    }
                    if let Some(id) = source {
                        let mut e = self.entry(store, id)?;
                        e.cursor = next_cursor;
                        self.install(store, id, e)?;
                    } else {
                        self.working.root_cursor = next_cursor;
                    }
                }
                ScanRead::End { .. } => {
                    if let Some(id) = source {
                        let mut e = self.entry(store, id)?;
                        e.flags |= DONE;
                        self.install(store, id, e)?;
                        self.working.pending -= 1;
                    } else {
                        self.working.phase = GcPhase::Marking;
                    }
                }
                ScanRead::Yield => unreachable!(),
            }
            self.working.work = add(self.working.work, work)?;
            #[cfg(test)]
            crate::runtime::transaction::trace_measurement::record(
                self.working.epoch,
                self.working.view,
                self.working.work,
                work,
                bytes,
                source.is_none(),
            );
            self.changed = true;
            used.edges += 1;
            used.bytes += bytes;
            used.work += work;
        }
        Ok(used)
    }
}
