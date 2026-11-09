//! Test-only, thread-scoped copy primitive observations. The caller holds the
//! existing I/O measurement guard; nested validation belongs to its readback
//! operation. No publication or persistence behavior depends on these counters.

use crate::runtime::vm::block_region::io_measurement::{self, Snapshot};
use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::time::Instant;

#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Phase {
    Allocate,
    SourceValidation,
    Copy,
    Readback,
    Finish,
    Publish,
}

pub(crate) const PHASES: [Phase; 6] = [
    Phase::Allocate,
    Phase::SourceValidation,
    Phase::Copy,
    Phase::Readback,
    Phase::Finish,
    Phase::Publish,
];

impl Phase {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Allocate => "allocate",
            Self::SourceValidation => "source_validation",
            Self::Copy => "copy",
            Self::Readback => "readback",
            Self::Finish => "finish",
            Self::Publish => "publish",
        }
    }
}

/// Successful application primitive requests, not physical device traffic.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sample {
    pub(crate) calls: u64,
    pub(crate) nanos: u64,
    pub(crate) read_bytes: u64,
    pub(crate) write_bytes: u64,
    pub(crate) flush_calls: u64,
    pub(crate) flush_requested_bytes: u64,
    pub(crate) fences: u64,
    pub(crate) valid: bool,
}

impl Default for Sample {
    fn default() -> Self {
        Self {
            calls: 0,
            nanos: 0,
            read_bytes: 0,
            write_bytes: 0,
            flush_calls: 0,
            flush_requested_bytes: 0,
            fences: 0,
            valid: true,
        }
    }
}

struct State {
    samples: [Sample; 6],
    in_phase: bool,
}

std::thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

pub(crate) struct Run {
    armed: bool,
    _thread: PhantomData<Rc<()>>,
}

pub(crate) fn begin() -> Run {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        assert!(state.is_none(), "nested copy measurement runs");
        *state = Some(State {
            samples: [Sample::default(); 6],
            in_phase: false,
        });
    });
    Run {
        armed: true,
        _thread: PhantomData,
    }
}

impl Run {
    pub(crate) fn finish(mut self) -> [Sample; 6] {
        let state = STATE.with(|state| state.borrow_mut().take().unwrap());
        assert!(!state.in_phase, "unfinished copy measurement phase");
        self.armed = false;
        state.samples
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if self.armed {
            STATE.with(|state| *state.borrow_mut() = None);
        }
    }
}

pub(crate) struct Timer {
    phase: Phase,
    start: Instant,
    before: Snapshot,
    _thread: PhantomData<Rc<()>>,
}

pub(crate) fn enter(phase: Phase) -> Option<Timer> {
    let enabled = STATE.with(|state| {
        let mut state = state.borrow_mut();
        match state.as_mut() {
            Some(state) if !state.in_phase => {
                state.in_phase = true;
                true
            }
            _ => false,
        }
    });
    enabled.then(|| Timer {
        phase,
        before: io_measurement::snapshot(),
        start: Instant::now(),
        _thread: PhantomData,
    })
}

impl Drop for Timer {
    fn drop(&mut self) {
        let elapsed = self.start.elapsed().as_nanos();
        let after = io_measurement::snapshot();
        STATE.with(|state| {
            let mut state = state.borrow_mut();
            let state = state.as_mut().expect("copy measurement ended inside phase");
            let sample = &mut state.samples[self.phase as usize];
            sample.valid &= !self.before.counter_overflowed && !after.counter_overflowed;
            let mut add = |target: &mut u64, value: Option<u64>| {
                if let Some(sum) = value.and_then(|value| target.checked_add(value)) {
                    *target = sum;
                } else {
                    sample.valid = false;
                }
            };
            add(&mut sample.calls, Some(1));
            add(&mut sample.nanos, u64::try_from(elapsed).ok());
            macro_rules! delta {
                ($field:ident, $counter:ident) => {
                    add(
                        &mut sample.$field,
                        after.$counter.checked_sub(self.before.$counter),
                    );
                };
            }
            delta!(read_bytes, read_successful_bytes);
            delta!(write_bytes, write_successful_bytes);
            delta!(flush_calls, flush_successful_calls);
            delta!(flush_requested_bytes, flush_successful_requested_bytes);
            add(
                &mut sample.fences,
                after
                    .fence_data_successful_calls
                    .checked_sub(self.before.fence_data_successful_calls)
                    .and_then(|data| {
                        after
                            .fence_all_successful_calls
                            .checked_sub(self.before.fence_all_successful_calls)
                            .and_then(|all| data.checked_add(all))
                    }),
            );
            state.in_phase = false;
        });
    }
}
