//! Opt-in test measurement at the FileBackedMapping boundary.
//!
//! `let _run = begin(); ... snapshot()` measures mappings first seen on the
//! guard thread, then follows those mappings across threads. Other tests' mappings
//! are excluded. Begin before creating/using a mapping on background workers:
//! worker-only mappings cannot be attributed automatically. Runs serialize;
//! nested guards panic. Counters and mapping history have fixed storage. Overflow
//! is explicit; no event log or global allocator instrumentation is used.
//!
//! Bytes are application requests, not unique dirty bytes or device traffic.
//! Write categories identify primitive call sites; untagged writes remain Unclassified. Reads count valid mapped range
//! exposure (before the callback), not callback success or device read traffic.
//! DAX wrappers are excluded: their CLWB/SFENCE path is not measured here.
//! File creation, truncation, set_len, directory sync and scratch I/O are outside
//! this observer. Failed operations contribute attempts but never successes.

use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

pub(crate) const MAPPING_REGISTRY_CAPACITY: usize = 256;

/// Primitive categories, not inferred object liveness or device traffic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum WriteClass {
    Unclassified,
    RecordAppend,
    LogAppend,
    Visibility,
    Allocator,
    Retirement,
    Bootstrap,
}
impl WriteClass {
    pub(crate) const ALL: [Self; 7] = [
        Self::Unclassified,
        Self::RecordAppend,
        Self::LogAppend,
        Self::Visibility,
        Self::Allocator,
        Self::Retirement,
        Self::Bootstrap,
    ];
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Unclassified => "Unclassified",
            Self::RecordAppend => "RecordAppend",
            Self::LogAppend => "LogAppend",
            Self::Visibility => "Visibility",
            Self::Allocator => "Allocator",
            Self::Retirement => "Retirement",
            Self::Bootstrap => "Bootstrap",
        }
    }
}
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct WriteCounters {
    pub write_attempted_calls: u64,
    pub write_attempted_bytes: u64,
    pub write_successful_calls: u64,
    pub write_successful_bytes: u64,
}
std::thread_local! { static WRITE_CLASS: Cell<WriteClass> = const { Cell::new(WriteClass::Unclassified) }; }
/// Thread-bound, allocation-free nesting; the innermost primitive wins.
pub(super) struct ClassGuard {
    previous: WriteClass,
    _thread_bound: PhantomData<Rc<()>>,
}
pub(super) fn classify(class: WriteClass) -> ClassGuard {
    ClassGuard {
        previous: WRITE_CLASS.replace(class),
        _thread_bound: PhantomData,
    }
}
impl Drop for ClassGuard {
    fn drop(&mut self) {
        WRITE_CLASS.set(self.previous);
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Snapshot {
    pub by_class: [WriteCounters; 7],
    pub write_attempted_calls: u64,
    pub write_attempted_bytes: u64,
    pub write_successful_calls: u64,
    pub write_successful_bytes: u64,
    pub read_attempted_calls: u64,
    pub read_attempted_bytes: u64,
    pub read_successful_calls: u64,
    pub read_successful_bytes: u64,
    pub flush_attempted_calls: u64,
    pub flush_attempted_requested_bytes: u64,
    pub flush_successful_calls: u64,
    pub flush_successful_requested_bytes: u64,
    pub flush_attempted_expanded_page_bytes: u64,
    pub flush_expanded_page_bytes: u64,
    pub flush_msync_attempted_calls: u64,
    pub flush_msync_successful_calls: u64,
    /// Exact length passed to msync (start aligned, end need not be).
    pub flush_msync_attempted_argument_bytes: u64,
    pub flush_msync_successful_argument_bytes: u64,
    pub fence_data_attempted_calls: u64,
    pub fence_data_successful_calls: u64,
    pub fence_all_attempted_calls: u64,
    pub fence_all_successful_calls: u64,
    /// Successful nonempty writes: compared with the preceding write to the
    /// same mapping. Nonadjacent includes overlapping and forward-gap writes.
    pub write_adjacent_transitions: u64,
    pub write_nonadjacent_transitions: u64,
    /// New start is less than the preceding successful write's start.
    pub write_backward_transitions: u64,
    /// Overlap with the immediately preceding successful write, not all history.
    pub write_overlap_previous_calls: u64,
    /// Change of mapping in the global successful nonempty write sequence.
    pub write_mapping_switches: u64,
    pub registered_mappings: u64,
    /// Owner-thread operations beyond registry capacity still count in totals,
    /// but lack per-mapping locality and cannot be followed on other threads.
    pub mapping_registry_overflow_calls: u64,
    pub dax_operations_excluded: u64,
    pub counter_overflowed: bool,
    pub write_classification: &'static str,
    pub dax_supported: bool,
    pub device_bytes_supported: bool,
    pub filesystem_operations_supported: bool,
}

#[derive(Clone, Copy)]
struct Entry {
    id: u64,
    last_start: u64,
    last_end: u64,
    written: bool,
}
const EMPTY: Entry = Entry {
    id: 0,
    last_start: 0,
    last_end: 0,
    written: false,
};

struct State {
    active: bool,
    run: u64,
    counters: Option<Snapshot>,
    mappings: [Entry; MAPPING_REGISTRY_CAPACITY],
    last_write_mapping: u64,
}

static SERIAL: Mutex<()> = Mutex::new(());
static STATE: Mutex<State> = Mutex::new(State {
    active: false,
    run: 0,
    counters: None,
    mappings: [EMPTY; MAPPING_REGISTRY_CAPACITY],
    last_write_mapping: 0,
});
static NEXT_MAPPING: AtomicU64 = AtomicU64::new(1);
static ACTIVE: AtomicBool = AtomicBool::new(false);
std::thread_local! { static OWNER: Cell<bool> = const { Cell::new(false) }; }

pub(crate) struct Guard {
    _serial: MutexGuard<'static, ()>,
    _thread_bound: PhantomData<Rc<()>>,
}

pub(crate) fn begin() -> Guard {
    assert!(
        !OWNER.get(),
        "nested I/O measurement guards are unsupported"
    );
    let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.run = state
        .run
        .checked_add(1)
        .expect("I/O measurement run ID exhausted");
    state.active = true;
    state.counters = Some(Snapshot {
        write_classification: "PrimitiveCallsiteV1",
        ..Snapshot::default()
    });
    state.mappings = [EMPTY; MAPPING_REGISTRY_CAPACITY];
    state.last_write_mapping = 0;
    OWNER.set(true);
    ACTIVE.store(true, Ordering::Release);
    Guard {
        _serial: serial,
        _thread_bound: PhantomData,
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::Release);
        STATE.lock().unwrap_or_else(|e| e.into_inner()).active = false;
        OWNER.set(false);
    }
}

/// Cumulative snapshot; outside a run returns the last run (or empty defaults).
pub(crate) fn snapshot() -> Snapshot {
    STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .counters
        .clone()
        .unwrap_or_else(|| Snapshot {
            write_classification: "PrimitiveCallsiteV1",
            ..Snapshot::default()
        })
}

#[derive(Debug)]
pub(super) struct Mapping {
    id: u64,
    dax: AtomicBool,
}
impl Mapping {
    pub(super) fn new() -> Self {
        let id = NEXT_MAPPING.fetch_add(1, Ordering::Relaxed);
        assert!(id != 0, "I/O measurement mapping IDs exhausted");
        Self {
            id,
            dax: AtomicBool::new(false),
        }
    }
    /// Called on every DAX access: only the first call writes, so the
    /// mapping's line stays shared between the workers using it.
    pub(super) fn exclude_dax(&self) {
        if !self.dax.load(Ordering::Relaxed) {
            self.dax.store(true, Ordering::Relaxed);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Write,
    Read,
    Flush,
    FenceData,
    FenceAll,
}

pub(super) struct Operation {
    run: u64,
    id: u64,
    kind: Kind,
    offset: u64,
    len: u64,
    msync_argument: u64,
    class: WriteClass,
}

// Saturation is explicit, never silent wrapping. u64 fields are JSON-friendly.
fn add(target: &mut u64, value: u64, overflow: &mut bool) {
    match target.checked_add(value) {
        Some(next) => *target = next,
        None => {
            *target = u64::MAX;
            *overflow = true;
        }
    }
}
macro_rules! count {
    ($s:expr, $field:ident, $value:expr) => {{
        let counters = &mut *($s);
        add(
            &mut counters.$field,
            $value,
            &mut counters.counter_overflowed,
        )
    }};
}

pub(super) fn attempt(mapping: &Mapping, kind: Kind, offset: usize, len: usize) -> Operation {
    let mut operation = Operation {
        run: 0,
        id: mapping.id,
        kind,
        offset: offset as u64,
        len: len as u64,
        msync_argument: 0,
        class: WRITE_CLASS.get(),
    };
    if !ACTIVE.load(Ordering::Acquire) {
        return operation;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !state.active {
        return operation;
    }
    let known = state.mappings.iter().any(|e| e.id == mapping.id);
    if !known && !OWNER.get() {
        return operation;
    }
    if mapping.dax.load(Ordering::Relaxed) {
        count!(state.counters.as_mut().unwrap(), dax_operations_excluded, 1);
        return operation;
    }
    if !known {
        if let Some(entry) = state.mappings.iter_mut().find(|e| e.id == 0) {
            entry.id = mapping.id;
            count!(state.counters.as_mut().unwrap(), registered_mappings, 1);
        } else {
            count!(
                state.counters.as_mut().unwrap(),
                mapping_registry_overflow_calls,
                1
            );
        }
    }
    operation.run = state.run;
    let c = state.counters.as_mut().unwrap();
    match kind {
        Kind::Write => {
            count!(c, write_attempted_calls, 1);
            count!(c, write_attempted_bytes, operation.len);
            let class = &mut c.by_class[operation.class as usize];
            add(
                &mut class.write_attempted_calls,
                1,
                &mut c.counter_overflowed,
            );
            add(
                &mut class.write_attempted_bytes,
                operation.len,
                &mut c.counter_overflowed,
            );
        }
        Kind::Read => {
            count!(c, read_attempted_calls, 1);
            count!(c, read_attempted_bytes, operation.len);
        }
        Kind::Flush => {
            count!(c, flush_attempted_calls, 1);
            count!(c, flush_attempted_requested_bytes, operation.len);
        }
        Kind::FenceData => count!(c, fence_data_attempted_calls, 1),
        Kind::FenceAll => count!(c, fence_all_attempted_calls, 1),
    }
    operation
}

impl Operation {
    pub(super) fn msync_attempt(&mut self, argument: usize, expanded: usize) {
        if self.run == 0 {
            return;
        }
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if !state.active || state.run != self.run {
            return;
        }
        let c = state.counters.as_mut().unwrap();
        count!(c, flush_msync_attempted_calls, 1);
        count!(c, flush_msync_attempted_argument_bytes, argument as u64);
        count!(c, flush_attempted_expanded_page_bytes, expanded as u64);
        self.msync_argument = argument as u64;
    }
    pub(super) fn success(self, expanded: usize) {
        if self.run == 0 {
            return;
        }
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if !state.active || state.run != self.run {
            return;
        }
        if matches!(self.kind, Kind::Write) && self.len != 0 {
            if let Some(index) = state.mappings.iter().position(|e| e.id == self.id) {
                let old = state.mappings[index];
                let c = state.counters.as_mut().unwrap();
                if old.written {
                    if self.offset == old.last_end {
                        count!(c, write_adjacent_transitions, 1);
                    } else {
                        count!(c, write_nonadjacent_transitions, 1);
                    }
                    if self.offset < old.last_start {
                        count!(c, write_backward_transitions, 1);
                    }
                    if self.offset < old.last_end && old.last_start < self.offset + self.len {
                        count!(c, write_overlap_previous_calls, 1);
                    }
                }
                state.mappings[index] = Entry {
                    id: self.id,
                    last_start: self.offset,
                    last_end: self.offset + self.len,
                    written: true,
                };
            }
            if state.last_write_mapping != 0 && state.last_write_mapping != self.id {
                count!(state.counters.as_mut().unwrap(), write_mapping_switches, 1);
            }
            state.last_write_mapping = self.id;
        }
        let c = state.counters.as_mut().unwrap();
        match self.kind {
            Kind::Write => {
                count!(c, write_successful_calls, 1);
                count!(c, write_successful_bytes, self.len);
                let class = &mut c.by_class[self.class as usize];
                add(
                    &mut class.write_successful_calls,
                    1,
                    &mut c.counter_overflowed,
                );
                add(
                    &mut class.write_successful_bytes,
                    self.len,
                    &mut c.counter_overflowed,
                );
            }
            Kind::Read => {
                count!(c, read_successful_calls, 1);
                count!(c, read_successful_bytes, self.len);
            }
            Kind::Flush => {
                count!(c, flush_successful_calls, 1);
                count!(c, flush_successful_requested_bytes, self.len);
                count!(c, flush_expanded_page_bytes, expanded as u64);
                count!(
                    c,
                    flush_msync_successful_argument_bytes,
                    self.msync_argument
                );
                if expanded != 0 {
                    count!(c, flush_msync_successful_calls, 1);
                }
            }
            Kind::FenceData => count!(c, fence_data_successful_calls, 1),
            Kind::FenceAll => count!(c, fence_all_successful_calls, 1),
        }
    }
}
