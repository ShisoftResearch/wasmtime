//! Same disappear/regression and changed-version rules as changed_versions,
//! with one ordered metadata entry per work unit and no full-map clone.
use super::*;
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};

#[derive(Debug, Default)]
pub(super) struct DeltaCursor {
    checking_current: bool,
    after: Option<u64>,
    delta: BTreeSet<u64>,
    outside_marks: usize,
    done: bool,
    poisoned: bool,
}
impl DeltaCursor {
    pub(super) fn step(
        &mut self,
        e: &BTreeMap<u64, u32>,
        f: &BTreeMap<u64, u32>,
        marks: &BTreeSet<u64>,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        ensure!(!self.poisoned, "F delta requires restart after error");
        let result = self.advance(e, f, marks, budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn advance(
        &mut self,
        e: &BTreeMap<u64, u32>,
        f: &BTreeMap<u64, u32>,
        marks: &BTreeSet<u64>,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let mut p = SourcePreparation::default();
        while p.work < budget.work && !self.done {
            let map = if self.checking_current { f } else { e };
            let lower = self.after.map_or(Unbounded, Excluded);
            if let Some((&object, &version)) = map.range((lower, Unbounded)).next() {
                if self.checking_current {
                    if e.get(&object) != Some(&version)
                        && self.delta.insert(object)
                        && !marks.contains(&object)
                    {
                        self.outside_marks += 1;
                    }
                } else {
                    let now = f.get(&object).with_context(|| {
                        format!(
                            "retained object {object} disappeared from current committed inventory"
                        )
                    })?;
                    ensure!(
                        *now >= version,
                        "committed record version regressed for retained object {object}: {version} -> {now}"
                    );
                }
                self.after = Some(object);
            } else if self.checking_current {
                self.done = true;
            } else {
                self.checking_current = true;
                self.after = None;
            }
            p.work += 1;
        }
        p.done = self.done;
        Ok(p)
    }
    #[cfg(test)]
    pub(super) fn union_count(&self, marks: &BTreeSet<u64>) -> usize {
        marks.len() + self.outside_marks
    }
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.delta.len()
    }
    pub(super) fn finish(self) -> Result<(BTreeSet<u64>, usize)> {
        ensure!(self.done && !self.poisoned, "F delta is incomplete");
        Ok((self.delta, self.outside_marks))
    }
}
