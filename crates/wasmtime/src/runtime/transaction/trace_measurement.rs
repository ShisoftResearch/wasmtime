//! Default-off observations of accepted logical marking work. Work ordinals
//! belong to one immutable graph view and survive checkpoint recovery. Their
//! union distinguishes forward work from repeated work without another log.
//! Failed/yielding graph callbacks and physical decoder CPU are not ordinals.

use super::durable_gc::GcView;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::rc::Rc;
use std::vec::Vec;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize)]
pub(crate) struct View {
    pub(crate) epoch: u64,
    pub(crate) generation: u64,
    pub(crate) publication_cut: u64,
    pub(crate) birth_frontier: u64,
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct Span {
    pub(crate) start: u64,
    pub(crate) end: u64,
}

#[derive(Debug, serde::Serialize)]
pub(crate) struct ViewSpans {
    pub(crate) view: View,
    pub(crate) spans: Vec<Span>,
}

#[derive(Debug, serde::Serialize)]
pub(crate) struct Sample {
    pub(crate) format: &'static str,
    pub(crate) callbacks: u64,
    pub(crate) total_work: u64,
    pub(crate) root_work: u64,
    pub(crate) object_work: u64,
    pub(crate) bytes: u64,
    pub(crate) distinct_ordinal_work: u64,
    pub(crate) repeated_ordinal_work: u64,
    pub(crate) views: Vec<ViewSpans>,
    pub(crate) valid: bool,
}

struct State {
    callbacks: u64,
    total_work: u64,
    root_work: u64,
    object_work: u64,
    bytes: u64,
    views: BTreeMap<View, Vec<Span>>,
    valid: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            callbacks: 0,
            total_work: 0,
            root_work: 0,
            object_work: 0,
            bytes: 0,
            views: BTreeMap::new(),
            valid: true,
        }
    }
}

std::thread_local! {
    static ACTIVE: RefCell<Option<State>> = const { RefCell::new(None) };
}

pub(crate) struct Run {
    _same_thread: PhantomData<Rc<()>>,
}

pub(crate) fn begin() -> Run {
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        assert!(active.is_none(), "trace observation cannot nest");
        *active = Some(State::default());
    });
    Run {
        _same_thread: PhantomData,
    }
}

impl Run {
    pub(crate) fn finish(self) -> Sample {
        ACTIVE.with(|active| active.borrow_mut().take().unwrap().finish())
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        ACTIVE.with(|active| {
            active.borrow_mut().take();
        });
    }
}

fn add(value: &mut u64, delta: u64, valid: &mut bool) {
    match value.checked_add(delta) {
        Some(sum) => *value = sum,
        None => *valid = false,
    }
}

impl State {
    fn record(&mut self, view: View, end: u64, work: u64, bytes: u64, root: bool) {
        let Some(start) = end.checked_sub(work).filter(|_| work > 0) else {
            self.valid = false;
            return;
        };
        add(&mut self.callbacks, 1, &mut self.valid);
        add(&mut self.total_work, work, &mut self.valid);
        add(&mut self.bytes, bytes, &mut self.valid);
        add(
            if root {
                &mut self.root_work
            } else {
                &mut self.object_work
            },
            work,
            &mut self.valid,
        );
        let spans = self.views.entry(view).or_default();
        // Recovery within one scope may revisit any previously accepted range.
        // Keep a sorted union rather than assuming that ordinals only increase.
        let mut merged = Span { start, end };
        let at = spans.partition_point(|span| span.end < start);
        let mut to = at;
        while to < spans.len() && spans[to].start <= merged.end {
            merged.start = merged.start.min(spans[to].start);
            merged.end = merged.end.max(spans[to].end);
            to += 1;
        }
        spans.splice(at..to, [merged]);
    }

    fn finish(mut self) -> Sample {
        let mut distinct = 0;
        for spans in self.views.values() {
            for span in spans {
                add(&mut distinct, span.end - span.start, &mut self.valid);
            }
        }
        let repeated = self.total_work.checked_sub(distinct).unwrap_or_else(|| {
            self.valid = false;
            0
        });
        Sample {
            format: "gc-trace-work-v1",
            callbacks: self.callbacks,
            total_work: self.total_work,
            root_work: self.root_work,
            object_work: self.object_work,
            bytes: self.bytes,
            distinct_ordinal_work: distinct,
            repeated_ordinal_work: repeated,
            views: self
                .views
                .into_iter()
                .map(|(view, spans)| ViewSpans { view, spans })
                .collect(),
            valid: self.valid,
        }
    }
}

pub(crate) fn record(epoch: u64, view: GcView, end: u64, work: u64, bytes: u64, root: bool) {
    ACTIVE.with(|active| {
        if let Some(state) = active.borrow_mut().as_mut() {
            state.record(
                View {
                    epoch,
                    generation: view.generation,
                    publication_cut: view.publication_cut,
                    birth_frontier: view.birth_frontier,
                },
                end,
                work,
                bytes,
                root,
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_union_distinguishes_recovery_repeats_from_another_view() {
        let run = begin();
        let view = GcView {
            generation: 1,
            publication_cut: 2,
            birth_frontier: 3,
        };
        record(1, view, 4, 4, 32, true);
        record(1, view, 8, 4, 32, false);
        record(1, view, 6, 2, 16, false);
        record(2, view, 4, 4, 32, true);
        let sample = run.finish();
        assert!(sample.valid);
        assert_eq!(sample.callbacks, 4);
        assert_eq!(sample.total_work, 14);
        assert_eq!(sample.distinct_ordinal_work, 12);
        assert_eq!(sample.repeated_ordinal_work, 2);
        assert_eq!(sample.root_work + sample.object_work, sample.total_work);
        assert_eq!(sample.views.len(), 2);
        assert_eq!(sample.views[0].spans.len(), 1);
        assert_eq!(
            (sample.views[0].spans[0].start, sample.views[0].spans[0].end),
            (0, 8)
        );
    }

    #[test]
    fn trace_observer_disjoint_ranges_reset_drop_and_invalid_ordinals() {
        let run = begin();
        record(1, GcView::default(), 8, 2, 8, false);
        record(1, GcView::default(), 2, 2, 8, true);
        let sample = run.finish();
        assert!(sample.valid);
        assert_eq!(sample.distinct_ordinal_work, 4);
        assert_eq!(sample.views[0].spans.len(), 2);
        let run = begin();
        record(1, GcView::default(), 0, 1, 1, false);
        assert!(!run.finish().valid);
        drop(begin());
        assert_eq!(begin().finish().total_work, 0);
    }
}
