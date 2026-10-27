//! Opt-in requested Rust-heap accounting for Linux libtests only.
//!
//! Linked only by the Linux test configuration. Production builds never contain
//! this allocator; accounting remains opt-in for each measurement run.
//! System receives the original pointer, Layout and realloc size unchanged.
//! No headers, pointer adjustment, logging or allocation occur in the observer.
//!
//! Start before building resident state to include that state. Allocations that
//! predate a run are not a heap census. Allocation origin is the innermost
//! process-wide phase at operation entry, unless a thread-local resident_scope
//! explicitly labels that allocation Resident. Realloc preserves its original
//! origin: remaining GC-origin live bytes are NOT claimed to be pure workspace.
//! Activity counters additionally charge requests to the phase doing the work.
//! Resident hooks cover transactional record-cell growth, volatile arena/body
//! ownership, decoded payloads, sparse object slots and bridge maps, selected
//! persistent object/root/version/layout inserts, and recovered metadata merges.
//! This is partial allocation-origin classification, not a resident heap census:
//! moved-in buffers retain their original origin and untagged retained allocations
//! remain in their initiating phase. Preparation scopes can also include short-
//! lived merge allocations; current bytes exclude them after they are freed.
//! Window peaks include nested phases and report both absolute live bytes and
//! growth above window entry. These are requested API-lifetime peaks, not RSS,
//! allocator-internal transient peaks, mmap usage or allocator metadata costs.
//! Realloc keeps the old request live until its hook finishes: a shrink racing
//! old-address reuse can report a conservative hook-lifetime overlap peak larger
//! than physical overlap. Usable-byte peaks have the same limitation.
//! Use ONE run per exact benchmark test process, spanning all its scenarios;
//! never reset a live pointer map between scenarios. Measure latency separately
//! with profiling disabled, because the armed observer serializes bookkeeping.
//!
//! Process-wide phases include worker allocations. Callers must quiesce/join
//! workers at phase/run boundaries and exclude unrelated background work. Known
//! allocator operations crossing a boundary invalidate the run; unrelated work
//! that starts outside the armed interval cannot be discovered retroactively.
//!
//! The fixed pointer table is instrumentation storage, NOT a GC memory cap.
//! Overflow never changes the System allocation result: it makes measurement
//! INVALID. Because an omitted live pointer cannot then be proved dead, overflow
//! permanently prevents another run on that recorder. No reset bypass exists.
//! Recorded survivors continue to be tracked after Run drop, including frees on
//! other threads. A new run is refused until all recorded survivors/in-flight
//! operations/phase guards are gone. The static table itself is not heap usage;
//! `instrumentation_bytes()` reports its separate fixed cost.
#![cfg(all(test, target_os = "linux"))]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

pub(crate) const TABLE_CAPACITY: usize = 262_144;
const MAX_WINDOWS: usize = 64;
pub(crate) const PHASES: usize = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde_derive::Serialize)]
#[repr(usize)]
pub(crate) enum Phase {
    /// Default unscoped work, including application, harness, JIT and engine setup.
    #[serde(rename = "unscoped_application_harness_jit")]
    Application = 0,
    #[serde(rename = "gc")]
    Gc = 1,
    #[serde(rename = "recovery")]
    Recovery = 2,
    #[serde(rename = "resident")]
    Resident = 3,
}
impl Phase {
    pub(crate) const fn ledger_label(self) -> &'static str {
        match self {
            Self::Application => "unscoped_application_harness_jit",
            Self::Gc => "gc",
            Self::Recovery => "recovery",
            Self::Resident => "resident",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde_derive::Serialize)]
pub(crate) enum UsableSize {
    Disabled,
    /// Calls Linux malloc_usable_size only on live pointers returned by System.
    /// Usable payload excludes allocator metadata and external fragmentation.
    LinuxSystem,
}
#[derive(Clone, Copy, Debug, serde_derive::Serialize)]
pub(crate) struct Config {
    pub(crate) usable_size: UsableSize,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            usable_size: UsableSize::Disabled,
        }
    }
}

/// Stable bits so a ledger can preserve every reason without allocating strings.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde_derive::Serialize)]
pub(crate) struct Invalid(pub(crate) u32);
impl Invalid {
    pub(crate) const TABLE_OVERFLOW: u32 = 1;
    pub(crate) const COUNTER_OVERFLOW: u32 = 1 << 1;
    pub(crate) const PHASE_ORDER: u32 = 1 << 2;
    pub(crate) const IN_FLIGHT_BOUNDARY: u32 = 1 << 3;
    pub(crate) const LIVE_PHASE_AT_FINISH: u32 = 1 << 4;
    pub(crate) const POINTER_CONFLICT: u32 = 1 << 5;
    pub(crate) const THREAD_ID_UNAVAILABLE: u32 = 1 << 6;
    pub(crate) const WINDOW_CAPACITY: u32 = 1 << 7;
    pub(crate) const RECORDER_POISONED: u32 = 1 << 8;
    pub(crate) fn contains(self, bit: u32) -> bool {
        self.0 & bit != 0
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde_derive::Serialize)]
pub(crate) enum MeasurementError {
    RunActive,
    NoActiveRun,
    LiveAllocations,
    InFlight,
    LivePhaseGuards,
    UnknownLiveAfterInvalidation,
    WindowCapacity,
    CounterExhausted,
}

#[derive(Clone, Copy, Debug, Default, serde_derive::Serialize)]
pub(crate) struct Bytes {
    pub(crate) current: u64,
    pub(crate) peak: u64,
    /// Successful allocation sizes, including the entire new size of realloc.
    pub(crate) cumulative: u64,
    pub(crate) freed: u64,
}
#[derive(Clone, Copy, Debug, Default, serde_derive::Serialize)]
pub(crate) struct Origin {
    pub(crate) requested: Bytes,
    pub(crate) usable: Bytes,
    /// Recorded lifetimes, including first-observed preexisting reallocations.
    pub(crate) allocations: u64,
    pub(crate) reallocations: u64,
    pub(crate) deallocations: u64,
    pub(crate) cross_thread_frees: u64,
    pub(crate) cross_phase_frees: u64,
}
#[derive(Clone, Copy, Debug, Default, serde_derive::Serialize)]
pub(crate) struct Activity {
    pub(crate) allocations: u64,
    pub(crate) zeroed_allocations: u64,
    pub(crate) reallocations: u64,
    pub(crate) deallocations: u64,
    pub(crate) failed_allocations: u64,
    pub(crate) failed_reallocations: u64,
    pub(crate) attempted_requested_bytes: u64,
    pub(crate) successful_requested_bytes: u64,
    pub(crate) realloc_new_requested_bytes: u64,
    pub(crate) freed_requested_bytes: u64,
    pub(crate) preexisting_reallocations: u64,
    pub(crate) untracked_frees: u64,
    pub(crate) untracked_free_requested_bytes: u64,
}
#[derive(Clone, Copy, Debug, Default, serde_derive::Serialize)]
pub(crate) struct Windows {
    pub(crate) completed: u64,
    pub(crate) peak_live_requested: u64,
    pub(crate) peak_requested_above_entry: u64,
    pub(crate) peak_live_usable: u64,
    pub(crate) peak_usable_above_entry: u64,
}
#[derive(Clone, Copy, Debug, serde_derive::Serialize)]
pub(crate) struct Snapshot {
    pub(crate) phase_order: [Phase; PHASES],
    pub(crate) run_id: u64,
    pub(crate) active: bool,
    pub(crate) invalid: Invalid,
    pub(crate) unknown_live: bool,
    pub(crate) live_allocations: u64,
    pub(crate) in_flight: u64,
    pub(crate) requested: Bytes,
    pub(crate) usable: Bytes,
    pub(crate) usable_enabled: bool,
    pub(crate) origins: [Origin; PHASES],
    pub(crate) activity: [Activity; PHASES],
    pub(crate) windows: [Windows; PHASES],
    /// [freeing phase][original allocation phase], requested bytes.
    pub(crate) frees_by_phase_and_origin: [[u64; PHASES]; PHASES],
    pub(crate) tail_frees: u64,
    pub(crate) tail_reallocations: u64,
    pub(crate) omitted_pointer_records: u64,
    pub(crate) resident_scopes_entered: u64,
}
impl Snapshot {
    pub(crate) fn is_valid(&self) -> bool {
        self.invalid.0 == 0 && self.in_flight == 0
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Slot {
    Empty,
    Tombstone,
    Live,
}
#[derive(Clone, Copy)]
struct Entry {
    slot: Slot,
    pointer: usize,
    requested: usize,
    usable: usize,
    origin: Phase,
    thread: u64,
}
impl Entry {
    const EMPTY: Self = Self {
        slot: Slot::Empty,
        pointer: 0,
        requested: 0,
        usable: 0,
        origin: Phase::Application,
        thread: 0,
    };
}
struct PointerTable<const N: usize> {
    entries: [Entry; N],
    used: usize,
}
impl<const N: usize> PointerTable<N> {
    const fn new() -> Self {
        assert!(N > 0 && N.is_power_of_two());
        Self {
            entries: [Entry::EMPTY; N],
            used: 0,
        }
    }
    fn start(pointer: usize) -> usize {
        (pointer
            .rotate_right(4)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15u64 as usize))
            & (N - 1)
    }
    fn find(&self, pointer: usize) -> Option<usize> {
        let start = Self::start(pointer);
        for n in 0..N {
            let index = (start + n) & (N - 1);
            let entry = self.entries[index];
            if entry.slot == Slot::Empty {
                return None;
            }
            if entry.slot == Slot::Live && entry.pointer == pointer {
                return Some(index);
            }
        }
        None
    }
    fn remove(&mut self, pointer: usize) -> Option<Entry> {
        let index = self.find(pointer)?;
        let entry = self.entries[index];
        self.entries[index].slot = Slot::Tombstone;
        self.used -= 1;
        Some(entry)
    }
    fn insert(&mut self, entry: Entry) -> Result<(), u32> {
        let start = Self::start(entry.pointer);
        let mut vacant = None;
        for n in 0..N {
            let index = (start + n) & (N - 1);
            let slot = self.entries[index];
            match slot.slot {
                Slot::Live if slot.pointer == entry.pointer => {
                    return Err(Invalid::POINTER_CONFLICT);
                }
                Slot::Live => {}
                Slot::Tombstone => {
                    if vacant.is_none() {
                        vacant = Some(index);
                    }
                }
                Slot::Empty => {
                    if vacant.is_none() {
                        vacant = Some(index);
                    }
                    break;
                }
            }
        }
        let index = vacant.ok_or(Invalid::TABLE_OVERFLOW)?;
        self.entries[index] = entry;
        self.used += 1;
        Ok(())
    }
    fn clear(&mut self) {
        self.entries.fill(Entry::EMPTY);
        self.used = 0;
    }
}

#[derive(Clone, Copy)]
struct Window {
    token: u64,
    phase: Phase,
    requested_entry: u64,
    usable_entry: u64,
    requested_peak: u64,
    usable_peak: u64,
}
impl Window {
    const EMPTY: Self = Self {
        token: 0,
        phase: Phase::Application,
        requested_entry: 0,
        usable_entry: 0,
        requested_peak: 0,
        usable_peak: 0,
    };
}
#[derive(Clone, Copy)]
struct Capture {
    run_id: u64,
    phase: Option<Phase>,
    origin: Option<Phase>,
    thread: u64,
    usable: bool,
    old: Option<Entry>,
}
const EMPTY_SNAPSHOT: Snapshot = {
    const BYTES: Bytes = Bytes {
        current: 0,
        peak: 0,
        cumulative: 0,
        freed: 0,
    };
    const ORIGIN: Origin = Origin {
        requested: BYTES,
        usable: BYTES,
        allocations: 0,
        reallocations: 0,
        deallocations: 0,
        cross_thread_frees: 0,
        cross_phase_frees: 0,
    };
    const ACTIVITY: Activity = Activity {
        allocations: 0,
        zeroed_allocations: 0,
        reallocations: 0,
        deallocations: 0,
        failed_allocations: 0,
        failed_reallocations: 0,
        attempted_requested_bytes: 0,
        successful_requested_bytes: 0,
        realloc_new_requested_bytes: 0,
        freed_requested_bytes: 0,
        preexisting_reallocations: 0,
        untracked_frees: 0,
        untracked_free_requested_bytes: 0,
    };
    const WINDOWS: Windows = Windows {
        completed: 0,
        peak_live_requested: 0,
        peak_requested_above_entry: 0,
        peak_live_usable: 0,
        peak_usable_above_entry: 0,
    };
    Snapshot {
        phase_order: [
            Phase::Application,
            Phase::Gc,
            Phase::Recovery,
            Phase::Resident,
        ],
        run_id: 0,
        active: false,
        invalid: Invalid(0),
        unknown_live: false,
        live_allocations: 0,
        in_flight: 0,
        requested: BYTES,
        usable: BYTES,
        usable_enabled: false,
        origins: [ORIGIN; PHASES],
        activity: [ACTIVITY; PHASES],
        windows: [WINDOWS; PHASES],
        frees_by_phase_and_origin: [[0; PHASES]; PHASES],
        tail_frees: 0,
        tail_reallocations: 0,
        omitted_pointer_records: 0,
        resident_scopes_entered: 0,
    }
};
struct Recorder<const N: usize> {
    table: PointerTable<N>,
    stats: Snapshot,
    frames: [Window; MAX_WINDOWS],
    depth: usize,
    guards: usize,
    next_window: u64,
}
impl<const N: usize> Recorder<N> {
    const fn new() -> Self {
        Self {
            table: PointerTable::new(),
            stats: EMPTY_SNAPSHOT,
            frames: [Window::EMPTY; MAX_WINDOWS],
            depth: 0,
            guards: 0,
            next_window: 1,
        }
    }
    fn invalidate(&mut self, bit: u32) {
        self.stats.invalid.0 |= bit;
    }
    fn add(value: &mut u64, amount: u64, invalid: &mut Invalid) {
        match value.checked_add(amount) {
            Some(next) => *value = next,
            None => {
                *value = u64::MAX;
                invalid.0 |= Invalid::COUNTER_OVERFLOW;
            }
        }
    }
    fn sub(value: &mut u64, amount: u64, invalid: &mut Invalid) {
        match value.checked_sub(amount) {
            Some(next) => *value = next,
            None => {
                *value = 0;
                invalid.0 |= Invalid::COUNTER_OVERFLOW;
            }
        }
    }
    fn bytes_add(bytes: &mut Bytes, amount: usize, invalid: &mut Invalid) {
        Self::add(&mut bytes.current, amount as u64, invalid);
        Self::add(&mut bytes.cumulative, amount as u64, invalid);
        bytes.peak = bytes.peak.max(bytes.current);
    }
    fn bytes_remove(bytes: &mut Bytes, amount: usize, invalid: &mut Invalid) {
        Self::sub(&mut bytes.current, amount as u64, invalid);
        Self::add(&mut bytes.freed, amount as u64, invalid);
    }
    fn update_windows(&mut self) {
        if self.stats.active {
            for frame in &mut self.frames[..self.depth] {
                frame.requested_peak = frame.requested_peak.max(self.stats.requested.current);
                frame.usable_peak = frame.usable_peak.max(self.stats.usable.current);
            }
        }
        if self.stats.invalid.contains(Invalid::COUNTER_OVERFLOW) {
            self.stats.unknown_live = true;
        }
    }
    fn phase(&self) -> Option<Phase> {
        if self.stats.active {
            Some(self.frames[self.depth - 1].phase)
        } else {
            None
        }
    }
    fn begin(&mut self, config: Config) -> Result<u64, MeasurementError> {
        if self.stats.active {
            return Err(MeasurementError::RunActive);
        }
        if self.stats.unknown_live {
            return Err(MeasurementError::UnknownLiveAfterInvalidation);
        }
        if self.stats.in_flight != 0 {
            return Err(MeasurementError::InFlight);
        }
        if self.stats.live_allocations != 0 || self.table.used != 0 {
            return Err(MeasurementError::LiveAllocations);
        }
        if self.guards != 0 {
            return Err(MeasurementError::LivePhaseGuards);
        }
        let id = self
            .stats
            .run_id
            .checked_add(1)
            .ok_or(MeasurementError::CounterExhausted)?;
        // Reset only after the complete lifetime of the preceding recorded run.
        self.table.clear();
        self.stats = EMPTY_SNAPSHOT;
        self.stats.run_id = id;
        self.stats.active = true;
        self.stats.usable_enabled = config.usable_size == UsableSize::LinuxSystem;
        self.frames[0] = Window::EMPTY;
        self.depth = 1;
        self.next_window = 1;
        Ok(id)
    }
    fn push_phase(&mut self, id: u64, phase: Phase) -> Result<u64, MeasurementError> {
        if !self.stats.active || self.stats.run_id != id {
            return Err(MeasurementError::NoActiveRun);
        }
        if self.stats.in_flight != 0 {
            self.invalidate(Invalid::IN_FLIGHT_BOUNDARY);
            return Err(MeasurementError::InFlight);
        }
        if self.depth == MAX_WINDOWS {
            self.invalidate(Invalid::WINDOW_CAPACITY);
            return Err(MeasurementError::WindowCapacity);
        }
        let token = self.next_window;
        self.next_window = match token.checked_add(1) {
            Some(next) => next,
            None => {
                self.invalidate(Invalid::COUNTER_OVERFLOW);
                self.stats.unknown_live = true;
                return Err(MeasurementError::CounterExhausted);
            }
        };
        self.frames[self.depth] = Window {
            token,
            phase,
            requested_entry: self.stats.requested.current,
            usable_entry: self.stats.usable.current,
            requested_peak: self.stats.requested.current,
            usable_peak: self.stats.usable.current,
        };
        self.depth += 1;
        self.guards += 1;
        Ok(token)
    }
    fn record_window(&mut self, frame: Window) {
        let stats = &mut self.stats.windows[frame.phase as usize];
        Self::add(&mut stats.completed, 1, &mut self.stats.invalid);
        stats.peak_live_requested = stats.peak_live_requested.max(frame.requested_peak);
        stats.peak_requested_above_entry = stats
            .peak_requested_above_entry
            .max(frame.requested_peak.saturating_sub(frame.requested_entry));
        stats.peak_live_usable = stats.peak_live_usable.max(frame.usable_peak);
        stats.peak_usable_above_entry = stats
            .peak_usable_above_entry
            .max(frame.usable_peak.saturating_sub(frame.usable_entry));
    }
    fn pop_phase(&mut self, id: u64, token: u64) {
        if id != self.stats.run_id {
            return;
        }
        self.guards = self.guards.saturating_sub(1);
        if !self.stats.active {
            return;
        }
        if self.stats.in_flight != 0 {
            self.invalidate(Invalid::IN_FLIGHT_BOUNDARY);
        }
        let Some(index) = self.frames[..self.depth]
            .iter()
            .position(|f| f.token == token)
        else {
            self.invalidate(Invalid::PHASE_ORDER);
            return;
        };
        if index + 1 != self.depth {
            self.invalidate(Invalid::PHASE_ORDER);
        }
        let frame = self.frames[index];
        self.frames.copy_within(index + 1..self.depth, index);
        self.depth -= 1;
        self.record_window(frame);
    }
    fn finish(&mut self, id: u64) {
        if !self.stats.active || self.stats.run_id != id {
            return;
        }
        if self.stats.in_flight != 0 {
            self.invalidate(Invalid::IN_FLIGHT_BOUNDARY);
        }
        if self.guards != 0 {
            self.invalidate(Invalid::LIVE_PHASE_AT_FINISH);
        }
        for index in 0..self.depth {
            self.record_window(self.frames[index]);
        }
        self.depth = 0;
        self.stats.active = false;
    }
    fn start(&mut self, old: Option<Entry>, thread: u64) -> Capture {
        Self::add(&mut self.stats.in_flight, 1, &mut self.stats.invalid);
        if thread == 0 {
            self.invalidate(Invalid::THREAD_ID_UNAVAILABLE);
        }
        Capture {
            run_id: self.stats.run_id,
            phase: self.phase(),
            origin: self.phase(),
            thread,
            usable: self.stats.usable_enabled,
            old,
        }
    }
    fn start_alloc(&mut self, thread: u64, size: usize, zeroed: bool) -> Option<Capture> {
        if !self.stats.active {
            return None;
        }
        let capture = self.start(None, thread);
        let activity = &mut self.stats.activity[capture.phase.unwrap() as usize];
        Self::add(&mut activity.allocations, 1, &mut self.stats.invalid);
        if zeroed {
            Self::add(&mut activity.zeroed_allocations, 1, &mut self.stats.invalid);
        }
        Self::add(
            &mut activity.attempted_requested_bytes,
            size as u64,
            &mut self.stats.invalid,
        );
        Some(capture)
    }
    fn insert(&mut self, entry: Entry) -> bool {
        if let Err(reason) = self.table.insert(entry) {
            self.invalidate(reason);
            self.stats.unknown_live = true;
            Self::add(
                &mut self.stats.omitted_pointer_records,
                1,
                &mut self.stats.invalid,
            );
            false
        } else {
            true
        }
    }
    fn finish_operation(&mut self, capture: Capture) {
        if capture.run_id != self.stats.run_id {
            self.invalidate(Invalid::POINTER_CONFLICT);
            self.stats.unknown_live = true;
        }
        Self::sub(&mut self.stats.in_flight, 1, &mut self.stats.invalid);
        self.update_windows();
    }
    fn add_entry_bytes(&mut self, entry: Entry) {
        Self::bytes_add(
            &mut self.stats.requested,
            entry.requested,
            &mut self.stats.invalid,
        );
        Self::bytes_add(
            &mut self.stats.usable,
            entry.usable,
            &mut self.stats.invalid,
        );
        let origin = &mut self.stats.origins[entry.origin as usize];
        Self::bytes_add(
            &mut origin.requested,
            entry.requested,
            &mut self.stats.invalid,
        );
        Self::bytes_add(&mut origin.usable, entry.usable, &mut self.stats.invalid);
    }
    fn remove_entry_bytes(&mut self, entry: Entry) {
        Self::bytes_remove(
            &mut self.stats.requested,
            entry.requested,
            &mut self.stats.invalid,
        );
        Self::bytes_remove(
            &mut self.stats.usable,
            entry.usable,
            &mut self.stats.invalid,
        );
        let origin = &mut self.stats.origins[entry.origin as usize];
        Self::bytes_remove(
            &mut origin.requested,
            entry.requested,
            &mut self.stats.invalid,
        );
        Self::bytes_remove(&mut origin.usable, entry.usable, &mut self.stats.invalid);
    }
    fn finish_alloc(&mut self, capture: Capture, pointer: usize, size: usize, usable: usize) {
        if pointer == 0 {
            if let Some(phase) = capture.phase {
                Self::add(
                    &mut self.stats.activity[phase as usize].failed_allocations,
                    1,
                    &mut self.stats.invalid,
                );
            }
        } else {
            let entry = Entry {
                slot: Slot::Live,
                pointer,
                requested: size,
                usable,
                origin: capture.origin.unwrap_or(Phase::Application),
                thread: capture.thread,
            };
            if self.insert(entry) {
                Self::add(&mut self.stats.live_allocations, 1, &mut self.stats.invalid);
                Self::add(
                    &mut self.stats.origins[entry.origin as usize].allocations,
                    1,
                    &mut self.stats.invalid,
                );
                self.add_entry_bytes(entry);
            }
            if let Some(phase) = capture.phase {
                Self::add(
                    &mut self.stats.activity[phase as usize].successful_requested_bytes,
                    size as u64,
                    &mut self.stats.invalid,
                );
            }
        }
        self.finish_operation(capture);
    }
    fn start_free(&mut self, pointer: usize, layout_size: usize, thread: u64) -> Option<Capture> {
        let old = self.table.remove(pointer);
        if old.is_none() && !self.stats.active {
            return None;
        }
        let capture = self.start(old, thread);
        if let Some(phase) = capture.phase {
            let activity = &mut self.stats.activity[phase as usize];
            Self::add(&mut activity.deallocations, 1, &mut self.stats.invalid);
            if old.is_none() {
                Self::add(&mut activity.untracked_frees, 1, &mut self.stats.invalid);
                Self::add(
                    &mut activity.untracked_free_requested_bytes,
                    layout_size as u64,
                    &mut self.stats.invalid,
                );
            }
        } else {
            Self::add(&mut self.stats.tail_frees, 1, &mut self.stats.invalid);
        }
        if let Some(entry) = old {
            self.remove_entry_bytes(entry);
            Self::sub(&mut self.stats.live_allocations, 1, &mut self.stats.invalid);
            let origin = &mut self.stats.origins[entry.origin as usize];
            Self::add(&mut origin.deallocations, 1, &mut self.stats.invalid);
            if entry.thread != 0 && thread != 0 && entry.thread != thread {
                Self::add(&mut origin.cross_thread_frees, 1, &mut self.stats.invalid);
            }
            if let Some(phase) = capture.phase {
                if phase != entry.origin {
                    Self::add(&mut origin.cross_phase_frees, 1, &mut self.stats.invalid);
                }
                Self::add(
                    &mut self.stats.activity[phase as usize].freed_requested_bytes,
                    entry.requested as u64,
                    &mut self.stats.invalid,
                );
                Self::add(
                    &mut self.stats.frees_by_phase_and_origin[phase as usize]
                        [entry.origin as usize],
                    entry.requested as u64,
                    &mut self.stats.invalid,
                );
            }
        }
        Some(capture)
    }
    fn start_realloc(&mut self, pointer: usize, size: usize, thread: u64) -> Option<Capture> {
        // Remove BEFORE System can free/reuse the old address on another thread.
        // Keep its live-byte totals until success/failure is known.
        let old = self.table.remove(pointer);
        if old.is_none() && !self.stats.active {
            return None;
        }
        let capture = self.start(old, thread);
        if let Some(phase) = capture.phase {
            let activity = &mut self.stats.activity[phase as usize];
            Self::add(&mut activity.reallocations, 1, &mut self.stats.invalid);
            Self::add(
                &mut activity.attempted_requested_bytes,
                size as u64,
                &mut self.stats.invalid,
            );
            if old.is_none() {
                Self::add(
                    &mut activity.preexisting_reallocations,
                    1,
                    &mut self.stats.invalid,
                );
            }
        } else {
            Self::add(
                &mut self.stats.tail_reallocations,
                1,
                &mut self.stats.invalid,
            );
        }
        Some(capture)
    }
    fn finish_realloc(&mut self, capture: Capture, pointer: usize, size: usize, usable: usize) {
        if pointer == 0 {
            if let Some(old) = capture.old {
                self.insert(old);
            }
            if let Some(phase) = capture.phase {
                Self::add(
                    &mut self.stats.activity[phase as usize].failed_reallocations,
                    1,
                    &mut self.stats.invalid,
                );
            }
        } else {
            if let Some(old) = capture.old {
                self.remove_entry_bytes(old);
            }
            let entry = Entry {
                slot: Slot::Live,
                pointer,
                requested: size,
                usable,
                origin: capture
                    .old
                    .map_or(capture.origin.unwrap_or(Phase::Application), |e| e.origin),
                thread: capture.old.map_or(capture.thread, |e| e.thread),
            };
            if self.insert(entry) {
                if capture.old.is_none() {
                    Self::add(&mut self.stats.live_allocations, 1, &mut self.stats.invalid);
                    Self::add(
                        &mut self.stats.origins[entry.origin as usize].allocations,
                        1,
                        &mut self.stats.invalid,
                    );
                }
                Self::add(
                    &mut self.stats.origins[entry.origin as usize].reallocations,
                    1,
                    &mut self.stats.invalid,
                );
                self.add_entry_bytes(entry);
            } else if capture.old.is_some() {
                // The old allocation no longer exists, and its replacement is
                // now omitted. unknown_live forbids a misleading reset.
                Self::sub(&mut self.stats.live_allocations, 1, &mut self.stats.invalid);
            }
            if let Some(phase) = capture.phase {
                let activity = &mut self.stats.activity[phase as usize];
                Self::add(
                    &mut activity.successful_requested_bytes,
                    size as u64,
                    &mut self.stats.invalid,
                );
                Self::add(
                    &mut activity.realloc_new_requested_bytes,
                    size as u64,
                    &mut self.stats.invalid,
                );
            }
        }
        self.finish_operation(capture);
    }
    fn hooks_needed(&self) -> bool {
        self.stats.active
            || self.stats.live_allocations != 0
            || self.stats.in_flight != 0
            || self.stats.unknown_live
    }
    fn snapshot(&self) -> Snapshot {
        let mut snapshot = self.stats;
        for frame in &self.frames[..self.depth] {
            let stats = &mut snapshot.windows[frame.phase as usize];
            stats.peak_live_requested = stats.peak_live_requested.max(frame.requested_peak);
            stats.peak_requested_above_entry = stats
                .peak_requested_above_entry
                .max(frame.requested_peak.saturating_sub(frame.requested_entry));
            stats.peak_live_usable = stats.peak_live_usable.max(frame.usable_peak);
            stats.peak_usable_above_entry = stats
                .peak_usable_above_entry
                .max(frame.usable_peak.saturating_sub(frame.usable_entry));
        }
        snapshot
    }
}

#[derive(Clone, Copy)]
struct ResidentTag {
    recorder: usize,
    run_id: u64,
    depth: usize,
}
impl ResidentTag {
    const EMPTY: Self = Self {
        recorder: 0,
        run_id: 0,
        depth: 0,
    };
}
thread_local! { static RESIDENT_ORIGIN: Cell<ResidentTag> = const { Cell::new(ResidentTag::EMPTY) }; }

thread_local! { static THREAD_KEY: Cell<u64> = const { Cell::new(0) }; }
static NEXT_THREAD_KEY: AtomicU64 = AtomicU64::new(1);
fn thread_key() -> u64 {
    // Constant, no-Drop native TLS: no thread object, allocation or logging.
    THREAD_KEY
        .try_with(|slot| {
            if slot.get() != 0 {
                return slot.get();
            }
            let key = NEXT_THREAD_KEY
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                .unwrap_or(0);
            slot.set(key);
            key
        })
        .unwrap_or(0)
}

/// The same implementation is tested with tiny independent recorders so libtest
/// background allocations cannot make exact accounting assertions flaky.
struct MeasuringSystem<const N: usize> {
    enabled: AtomicBool,
    recorder: Mutex<Recorder<N>>,
}
impl<const N: usize> MeasuringSystem<N> {
    const fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            recorder: Mutex::new(Recorder::new()),
        }
    }
    fn lock(&self) -> MutexGuard<'_, Recorder<N>> {
        match self.recorder.lock() {
            Ok(guard) => guard,
            Err(error) => {
                let mut guard = error.into_inner();
                guard.invalidate(Invalid::RECORDER_POISONED);
                guard.stats.unknown_live = true;
                guard
            }
        }
    }
    fn refresh_enabled(&self, recorder: &Recorder<N>) {
        self.enabled
            .store(recorder.hooks_needed(), Ordering::Release);
    }
    fn begin(&self, config: Config) -> Result<Run<'_, N>, MeasurementError> {
        let mut recorder = self.lock();
        let id = recorder.begin(config)?;
        self.refresh_enabled(&recorder);
        Ok(Run {
            allocator: self,
            id,
            open: true,
            _same_thread: PhantomData,
        })
    }
    fn phase(&self, id: u64, phase: Phase) -> Result<PhaseWindow<'_, N>, MeasurementError> {
        let token = self.lock().push_phase(id, phase)?;
        Ok(PhaseWindow {
            allocator: self,
            id,
            token,
            _same_thread: PhantomData,
        })
    }
    fn override_origin(&self, capture: &mut Option<Capture>) {
        let Some(capture) = capture else {
            return;
        };
        if capture.phase.is_none() {
            return;
        }
        let key = self as *const Self as usize;
        match RESIDENT_ORIGIN.try_with(|slot| {
            let tag = slot.get();
            tag.depth != 0 && tag.recorder == key && tag.run_id == capture.run_id
        }) {
            Ok(true) => capture.origin = Some(Phase::Resident),
            Ok(false) => {}
            Err(_) => self.lock().invalidate(Invalid::THREAD_ID_UNAVAILABLE),
        }
    }
    fn resident_scope(&self) -> Option<ResidentScope<'_, N>> {
        if !self.enabled.load(Ordering::Acquire) {
            return None;
        }
        let mut recorder = self.lock();
        if !recorder.stats.active {
            return None;
        }
        let id = recorder.stats.run_id;
        let key = self as *const Self as usize;
        let Some(guards) = recorder.guards.checked_add(1) else {
            recorder.invalidate(Invalid::COUNTER_OVERFLOW);
            recorder.stats.unknown_live = true;
            return None;
        };
        let entered = RESIDENT_ORIGIN.try_with(|slot| {
            let tag = slot.get();
            if tag.depth != 0 && (tag.recorder != key || tag.run_id != id) {
                return Err(Invalid::PHASE_ORDER);
            }
            if tag.depth >= MAX_WINDOWS {
                return Err(Invalid::WINDOW_CAPACITY);
            }
            slot.set(ResidentTag {
                recorder: key,
                run_id: id,
                depth: tag.depth + 1,
            });
            Ok(())
        });
        match entered {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => {
                recorder.invalidate(reason);
                return None;
            }
            Err(_) => {
                recorder.invalidate(Invalid::THREAD_ID_UNAVAILABLE);
                return None;
            }
        }
        recorder.guards = guards;
        match recorder.stats.resident_scopes_entered.checked_add(1) {
            Some(next) => recorder.stats.resident_scopes_entered = next,
            None => {
                recorder.invalidate(Invalid::COUNTER_OVERFLOW);
                recorder.stats.unknown_live = true;
            }
        }
        Some(ResidentScope {
            allocator: self,
            id,
            _same_thread: PhantomData,
        })
    }
    fn snapshot(&self) -> Snapshot {
        self.lock().snapshot()
    }
}

// SAFETY: every operation forwards its unmodified Layout/pointer/size to System.
// Side-table accounting never changes the allocation result, including overflow.
unsafe impl<const N: usize> GlobalAlloc for MeasuringSystem<N> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !self.enabled.load(Ordering::Acquire) {
            // SAFETY: identical caller contract to System.
            return unsafe { System.alloc(layout) };
        }
        let thread = thread_key();
        let mut capture = self.lock().start_alloc(thread, layout.size(), false);
        self.override_origin(&mut capture);
        // SAFETY: identical caller contract to System, no observer lock held.
        let pointer = unsafe { System.alloc(layout) };
        if let Some(capture) = capture {
            // SAFETY: non-null pointer is a live System allocation.
            let usable = unsafe { usable_size(pointer, capture.usable) };
            let mut recorder = self.lock();
            recorder.finish_alloc(capture, pointer as usize, layout.size(), usable);
            self.refresh_enabled(&recorder);
        }
        pointer
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if !self.enabled.load(Ordering::Acquire) {
            // SAFETY: identical caller contract to System.
            return unsafe { System.alloc_zeroed(layout) };
        }
        let thread = thread_key();
        let mut capture = self.lock().start_alloc(thread, layout.size(), true);
        self.override_origin(&mut capture);
        // SAFETY: original Layout, System implements zero initialization.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if let Some(capture) = capture {
            // SAFETY: non-null pointer is a live System allocation.
            let usable = unsafe { usable_size(pointer, capture.usable) };
            let mut recorder = self.lock();
            recorder.finish_alloc(capture, pointer as usize, layout.size(), usable);
            self.refresh_enabled(&recorder);
        }
        pointer
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        if !self.enabled.load(Ordering::Acquire) {
            // SAFETY: identical caller contract to System.
            unsafe { System.dealloc(pointer, layout) };
            return;
        }
        let thread = thread_key();
        let capture = self
            .lock()
            .start_free(pointer as usize, layout.size(), thread);
        // SAFETY: original pointer/Layout; entry removed before pointer reuse.
        unsafe { System.dealloc(pointer, layout) };
        if let Some(capture) = capture {
            let mut recorder = self.lock();
            recorder.finish_operation(capture);
            self.refresh_enabled(&recorder);
        }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if !self.enabled.load(Ordering::Acquire) {
            // SAFETY: identical caller contract to System.
            return unsafe { System.realloc(pointer, layout, new_size) };
        }
        let thread = thread_key();
        let mut capture = self
            .lock()
            .start_realloc(pointer as usize, new_size, thread);
        self.override_origin(&mut capture);
        // SAFETY: original allocation/Layout/new_size, no observer lock held.
        let result = unsafe { System.realloc(pointer, layout, new_size) };
        if let Some(capture) = capture {
            // SAFETY: a non-null result is the live System replacement.
            let usable = unsafe { usable_size(result, capture.usable) };
            let mut recorder = self.lock();
            recorder.finish_realloc(capture, result as usize, new_size, usable);
            self.refresh_enabled(&recorder);
        }
        result
    }
}
unsafe fn usable_size(pointer: *mut u8, enabled: bool) -> usize {
    if !enabled || pointer.is_null() {
        return 0;
    }
    // SAFETY: called only before freeing a live allocation returned by System.
    unsafe { libc::malloc_usable_size(pointer.cast()) }
}

#[global_allocator]
static ALLOCATOR: MeasuringSystem<TABLE_CAPACITY> = MeasuringSystem::new();

pub(crate) struct Run<'a, const N: usize = TABLE_CAPACITY> {
    allocator: &'a MeasuringSystem<N>,
    id: u64,
    open: bool,
    _same_thread: PhantomData<Rc<()>>,
}
impl<const N: usize> Run<'_, N> {
    pub(crate) fn phase(&self, phase: Phase) -> Result<PhaseWindow<'_, N>, MeasurementError> {
        self.allocator.phase(self.id, phase)
    }
    pub(crate) fn snapshot(&self) -> Snapshot {
        self.allocator.snapshot()
    }
    pub(crate) fn finish(mut self) -> Snapshot {
        let mut recorder = self.allocator.lock();
        recorder.finish(self.id);
        self.allocator.refresh_enabled(&recorder);
        self.open = false;
        recorder.snapshot()
    }
}
impl<const N: usize> Drop for Run<'_, N> {
    fn drop(&mut self) {
        if self.open {
            let mut recorder = self.allocator.lock();
            recorder.finish(self.id);
            self.allocator.refresh_enabled(&recorder);
        }
    }
}
pub(crate) struct PhaseWindow<'a, const N: usize = TABLE_CAPACITY> {
    allocator: &'a MeasuringSystem<N>,
    id: u64,
    token: u64,
    _same_thread: PhantomData<Rc<()>>,
}
impl<const N: usize> Drop for PhaseWindow<'_, N> {
    fn drop(&mut self) {
        self.allocator.lock().pop_phase(self.id, self.token);
    }
}
/// Best-effort, thread-local allocation-origin annotation. This does not change
/// other workers' origins or the enclosing GC/Recovery activity/window. It is
/// inert without an active profile run. Instrumentation failures mark INVALID
/// and return None; they never return an algorithm error or allocate storage.
pub(crate) struct ResidentScope<'a, const N: usize = TABLE_CAPACITY> {
    allocator: &'a MeasuringSystem<N>,
    id: u64,
    _same_thread: PhantomData<Rc<()>>,
}
impl<const N: usize> Drop for ResidentScope<'_, N> {
    fn drop(&mut self) {
        let key = self.allocator as *const MeasuringSystem<N> as usize;
        let exited = RESIDENT_ORIGIN.try_with(|slot| {
            let tag = slot.get();
            if tag.recorder != key || tag.run_id != self.id || tag.depth == 0 {
                return false;
            }
            slot.set(if tag.depth == 1 {
                ResidentTag::EMPTY
            } else {
                ResidentTag {
                    depth: tag.depth - 1,
                    ..tag
                }
            });
            true
        });
        let mut recorder = self.allocator.lock();
        if recorder.stats.run_id == self.id {
            recorder.guards = recorder.guards.saturating_sub(1);
            match exited {
                Ok(true) => {}
                Ok(false) => recorder.invalidate(Invalid::PHASE_ORDER),
                Err(_) => recorder.invalidate(Invalid::THREAD_ID_UNAVAILABLE),
            }
        }
    }
}
pub(crate) fn resident_scope() -> Option<ResidentScope<'static>> {
    ALLOCATOR.resident_scope()
}

/// Process-wide activity/window scope for a harness-owned profile run. No run
/// is created implicitly. Known in-flight boundary failures mark INVALID before
/// returning their measurement error; they never change allocator results.
pub(crate) fn phase_scope(phase: Phase) -> Result<Option<PhaseWindow<'static>>, MeasurementError> {
    if !ALLOCATOR.enabled.load(Ordering::Acquire) {
        return Ok(None);
    }
    let mut recorder = ALLOCATOR.lock();
    if !recorder.stats.active {
        return Ok(None);
    }
    let id = recorder.stats.run_id;
    let token = recorder.push_phase(id, phase)?;
    Ok(Some(PhaseWindow {
        allocator: &ALLOCATOR,
        id,
        token,
        _same_thread: PhantomData,
    }))
}

pub(crate) fn begin(config: Config) -> Result<Run<'static>, MeasurementError> {
    ALLOCATOR.begin(config)
}
pub(crate) fn snapshot() -> Snapshot {
    ALLOCATOR.snapshot()
}
pub(crate) const fn instrumentation_bytes() -> usize {
    std::mem::size_of::<MeasuringSystem<TABLE_CAPACITY>>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn allocation_measurement_alignment_zeroed_and_actual_realloc_payload() {
        let allocator = MeasuringSystem::<16>::new();
        let run = allocator
            .begin(Config {
                usable_size: UsableSize::LinuxSystem,
            })
            .unwrap();
        let layout = Layout::from_size_align(37, 4096).unwrap();
        // SAFETY: each pointer is allocated/freed with its exact System Layout.
        unsafe {
            let pointer = allocator.alloc_zeroed(layout);
            assert!(!pointer.is_null());
            assert_eq!(pointer as usize % 4096, 0);
            assert!(
                std::slice::from_raw_parts(pointer, 37)
                    .iter()
                    .all(|b| *b == 0)
            );
            pointer.write_bytes(71, 37);
            let pointer = allocator.realloc(pointer, layout, 8193);
            assert!(!pointer.is_null());
            assert_eq!(pointer as usize % 4096, 0);
            assert!(
                std::slice::from_raw_parts(pointer, 37)
                    .iter()
                    .all(|b| *b == 71)
            );
            let pointer =
                allocator.realloc(pointer, Layout::from_size_align(8193, 4096).unwrap(), 13);
            assert!(!pointer.is_null());
            assert_eq!(pointer as usize % 4096, 0);
            assert!(
                std::slice::from_raw_parts(pointer, 13)
                    .iter()
                    .all(|b| *b == 71)
            );
            assert!(run.snapshot().usable.current >= 13);
            allocator.dealloc(pointer, Layout::from_size_align(13, 4096).unwrap());
        }
        let snapshot = run.finish();
        assert!(snapshot.is_valid());
        assert_eq!(snapshot.requested.current, 0);
        assert_eq!(snapshot.requested.peak, 8193);
        assert_eq!(snapshot.requested.cumulative, 37 + 8193 + 13);
        assert_eq!(snapshot.origins[0].reallocations, 2);
        assert_eq!(snapshot.activity[0].zeroed_allocations, 1);
    }
    #[test]
    fn allocation_measurement_nested_windows_origins_and_phase_frees() {
        let allocator = MeasuringSystem::<16>::new();
        let run = allocator.begin(Config::default()).unwrap();
        let layout = |size| Layout::from_size_align(size, 8).unwrap();
        // SAFETY: all allocations use live pointers and matching layouts.
        unsafe {
            let app = allocator.alloc(layout(10));
            let gc;
            let gc2;
            {
                let _gc = run.phase(Phase::Gc).unwrap();
                gc = allocator.alloc(layout(20));
                let recovery;
                {
                    let _recovery = run.phase(Phase::Recovery).unwrap();
                    recovery = allocator.alloc(layout(30));
                }
                allocator.dealloc(recovery, layout(30));
                gc2 = allocator.alloc(layout(25));
            }
            let app2 = allocator.alloc(layout(5));
            allocator.dealloc(app, layout(10));
            allocator.dealloc(app2, layout(5));
            allocator.dealloc(gc, layout(20));
            allocator.dealloc(gc2, layout(25));
        }
        let s = run.finish();
        assert!(s.is_valid());
        assert_eq!(s.requested.cumulative, 90);
        assert_eq!(s.requested.current, 0);
        assert_eq!(s.origins[Phase::Gc as usize].requested.cumulative, 45);
        assert_eq!(s.windows[Phase::Gc as usize].peak_requested_above_entry, 50);
        assert_eq!(
            s.windows[Phase::Recovery as usize].peak_requested_above_entry,
            30
        );
        assert_eq!(
            s.frees_by_phase_and_origin[Phase::Gc as usize][Phase::Recovery as usize],
            30
        );
    }
    #[test]
    fn allocation_measurement_cross_thread_free_after_run_keeps_origin() {
        let allocator = Arc::new(MeasuringSystem::<16>::new());
        let run = allocator.begin(Config::default()).unwrap();
        let layout = Layout::from_size_align(128, 64).unwrap();
        let pointer = {
            let _gc = run.phase(Phase::Gc).unwrap();
            // SAFETY: valid nonzero Layout.
            (unsafe { allocator.alloc(layout) }) as usize
        };
        let closed = run.finish();
        assert_eq!(closed.origins[1].requested.current, 128);
        assert!(matches!(
            allocator.begin(Config::default()),
            Err(MeasurementError::LiveAllocations)
        ));
        let worker = allocator.clone();
        std::thread::spawn(move || {
            // SAFETY: ownership of the exact allocation is transferred once.
            unsafe { worker.dealloc(pointer as *mut u8, layout) };
        })
        .join()
        .unwrap();
        let s = allocator.snapshot();
        assert!(s.is_valid());
        assert_eq!(s.requested.current, 0);
        assert_eq!(s.origins[1].cross_thread_frees, 1);
        assert_eq!(s.tail_frees, 1);
        allocator.begin(Config::default()).unwrap().finish();
    }
    #[test]
    fn allocation_measurement_realloc_same_moved_failure_and_old_address_reuse() {
        let mut recorder = Recorder::<8>::new();
        let id = recorder.begin(Config::default()).unwrap();
        let token = recorder.push_phase(id, Phase::Gc).unwrap();
        let capture = recorder.start_alloc(11, 10, false).unwrap();
        recorder.finish_alloc(capture, 0x1000, 10, 0);
        recorder.pop_phase(id, token);
        let c = recorder.start_realloc(0x1000, 20, 12).unwrap();
        recorder.finish_realloc(c, 0x1000, 20, 0);
        assert_eq!(
            recorder.table.entries[recorder.table.find(0x1000).unwrap()].origin,
            Phase::Gc
        );
        let c = recorder.start_realloc(0x1000, 30, 12).unwrap();
        // System may release the old address before the realloc hook completes.
        let other = recorder.start_alloc(12, 7, false).unwrap();
        recorder.finish_alloc(other, 0x1000, 7, 0);
        recorder.finish_realloc(c, 0x2000, 30, 0);
        assert_eq!(
            recorder.table.entries[recorder.table.find(0x2000).unwrap()].origin,
            Phase::Gc
        );
        assert_eq!(
            recorder.table.entries[recorder.table.find(0x1000).unwrap()].origin,
            Phase::Application
        );
        let c = recorder.start_realloc(0x2000, 40, 12).unwrap();
        recorder.finish_realloc(c, 0, 40, 0);
        let old = recorder.table.entries[recorder.table.find(0x2000).unwrap()];
        assert_eq!(old.requested, 30);
        assert_eq!(old.thread, 11);
        assert_eq!(recorder.stats.requested.current, 37);
        assert_eq!(recorder.stats.activity[0].failed_reallocations, 1);
        assert_eq!(
            recorder.stats.origins[Phase::Gc as usize].requested.current,
            30
        );
        assert_eq!(recorder.stats.activity[0].realloc_new_requested_bytes, 50);
        assert!(recorder.snapshot().is_valid());
    }
    #[test]
    fn allocation_measurement_overflow_invalidates_without_failing_system() {
        let allocator = MeasuringSystem::<2>::new();
        let run = allocator.begin(Config::default()).unwrap();
        let layout = Layout::from_size_align(19, 32).unwrap();
        // SAFETY: all three System allocations are real, despite two observer slots.
        unsafe {
            let a = allocator.alloc(layout);
            let b = allocator.alloc(layout);
            let c = allocator.alloc(layout);
            assert!(!a.is_null() && !b.is_null() && !c.is_null());
            c.write_bytes(5, 19);
            assert!(run.snapshot().invalid.contains(Invalid::TABLE_OVERFLOW));
            allocator.dealloc(a, layout);
            allocator.dealloc(b, layout);
            allocator.dealloc(c, layout);
        }
        let s = run.finish();
        assert!(!s.is_valid());
        assert_eq!(s.live_allocations, 0);
        assert_eq!(s.omitted_pointer_records, 1);
        assert!(matches!(
            allocator.begin(Config::default()),
            Err(MeasurementError::UnknownLiveAfterInvalidation)
        ));
    }
    #[test]
    fn allocation_measurement_overlapping_runs_and_phase_order_are_explicit() {
        let allocator = MeasuringSystem::<8>::new();
        let run = allocator.begin(Config::default()).unwrap();
        assert!(matches!(
            allocator.begin(Config::default()),
            Err(MeasurementError::RunActive)
        ));
        // Deliberately bypass Run's borrow-scoped convenience to exercise misuse.
        let outer = allocator.phase(run.id, Phase::Gc).unwrap();
        let inner = allocator.phase(run.id, Phase::Recovery).unwrap();
        drop(outer);
        drop(inner);
        let s = run.finish();
        assert!(s.invalid.contains(Invalid::PHASE_ORDER));
        let next = allocator.begin(Config::default()).unwrap().finish();
        assert!(next.is_valid());
    }
    #[test]
    fn allocation_measurement_inflight_boundary_and_preexisting_realloc() {
        let mut recorder = Recorder::<4>::new();
        let id = recorder.begin(Config::default()).unwrap();
        let capture = recorder.start_alloc(1, 12, false).unwrap();
        assert_eq!(
            recorder.push_phase(id, Phase::Gc),
            Err(MeasurementError::InFlight)
        );
        recorder.finish_alloc(capture, 0x1000, 12, 0);
        let c = recorder.start_realloc(0x2000, 23, 2).unwrap();
        recorder.finish_realloc(c, 0x3000, 23, 0);
        assert_eq!(recorder.stats.activity[0].preexisting_reallocations, 1);
        assert_eq!(recorder.stats.requested.current, 35);
        assert!(
            recorder
                .snapshot()
                .invalid
                .contains(Invalid::IN_FLIGHT_BOUNDARY)
        );
    }
    #[test]
    fn allocation_measurement_resident_origin_is_thread_local_activity_stays_gc() {
        let allocator = Arc::new(MeasuringSystem::<16>::new());
        assert!(allocator.resident_scope().is_none());
        let run = allocator.begin(Config::default()).unwrap();
        let layout = |size| Layout::from_size_align(size, 8).unwrap();
        let gc = run.phase(Phase::Gc).unwrap();
        // SAFETY: each allocation is freed once with its exact current Layout.
        unsafe {
            let old_gc = allocator.alloc(layout(32));
            let resident = allocator.resident_scope().unwrap();
            let nested_resident = allocator.resident_scope().unwrap();
            let owned = allocator.alloc(layout(64));
            let old_gc = allocator.realloc(old_gc, layout(32), 96);
            assert!(!old_gc.is_null() && !owned.is_null());
            let worker = allocator.clone();
            std::thread::spawn(move || {
                // The worker is inside the process-wide GC window, but it did
                // not enter this thread's resident-owner annotation.
                let pointer = worker.alloc(Layout::from_size_align(24, 8).unwrap());
                assert!(!pointer.is_null());
                worker.dealloc(pointer, Layout::from_size_align(24, 8).unwrap());
            })
            .join()
            .unwrap();
            let s = run.snapshot();
            assert_eq!(s.origins[Phase::Resident as usize].requested.current, 64);
            assert_eq!(s.origins[Phase::Gc as usize].requested.current, 96);
            assert_eq!(s.activity[Phase::Resident as usize].allocations, 0);
            assert_eq!(s.activity[Phase::Gc as usize].allocations, 3);
            assert_eq!(
                s.activity[Phase::Gc as usize].realloc_new_requested_bytes,
                96
            );
            assert_eq!(s.windows[Phase::Gc as usize].peak_live_requested, 184);
            drop(resident); // Same-owner resident nesting does not change phase.
            drop(nested_resident);
            allocator.dealloc(old_gc, layout(96));
            allocator.dealloc(owned, layout(64));
        }
        drop(gc);
        let s = run.finish();
        assert!(s.is_valid());
        assert_eq!(s.resident_scopes_entered, 2);
        assert_eq!(s.requested.current, 0);
        assert!(allocator.resident_scope().is_none());
    }
    #[test]
    fn allocation_measurement_resident_boundaries_invalidate_without_algorithm_error() {
        let allocator = MeasuringSystem::<4>::new();
        let run = allocator.begin(Config::default()).unwrap();
        let scopes: [_; MAX_WINDOWS] = std::array::from_fn(|_| allocator.resident_scope().unwrap());
        assert!(allocator.resident_scope().is_none());
        assert!(run.snapshot().invalid.contains(Invalid::WINDOW_CAPACITY));
        // The measurement failed, but the actual allocation still succeeds.
        let layout = Layout::from_size_align(8, 8).unwrap();
        // SAFETY: valid allocation, then matching deallocation.
        unsafe {
            let pointer = allocator.alloc(layout);
            assert!(!pointer.is_null());
            allocator.dealloc(pointer, layout);
        }
        drop(scopes);
        let closed = run.finish();
        assert!(!closed.is_valid());
        let run = allocator.begin(Config::default()).unwrap();
        let scope = allocator.resident_scope().unwrap();
        assert!(run.finish().invalid.contains(Invalid::LIVE_PHASE_AT_FINISH));
        assert!(matches!(
            allocator.begin(Config::default()),
            Err(MeasurementError::LivePhaseGuards)
        ));
        drop(scope);
        assert!(
            allocator
                .begin(Config::default())
                .unwrap()
                .finish()
                .is_valid()
        );
    }
    #[test]
    fn allocation_measurement_unarmed_global_system_passthrough_alignment() {
        let layout = Layout::from_size_align(53, 8192).unwrap();
        // SAFETY: global allocation/reallocation use the exact original Layout,
        // and the replacement is freed with its exact new size/alignment.
        unsafe {
            let pointer = std::alloc::alloc_zeroed(layout);
            assert!(!pointer.is_null());
            assert_eq!(pointer as usize % 8192, 0);
            assert!(
                std::slice::from_raw_parts(pointer, 53)
                    .iter()
                    .all(|b| *b == 0)
            );
            pointer.write_bytes(93, 53);
            let pointer = std::alloc::realloc(pointer, layout, 201);
            assert!(!pointer.is_null());
            assert_eq!(pointer as usize % 8192, 0);
            assert!(
                std::slice::from_raw_parts(pointer, 53)
                    .iter()
                    .all(|b| *b == 93)
            );
            std::alloc::dealloc(pointer, Layout::from_size_align(201, 8192).unwrap());
        }
    }
    #[test]
    fn allocation_measurement_shrink_reuse_peak_is_hook_lifetime_envelope() {
        let mut recorder = Recorder::<4>::new();
        recorder
            .begin(Config {
                usable_size: UsableSize::LinuxSystem,
            })
            .unwrap();
        let c = recorder.start_alloc(1, 10, false).unwrap();
        recorder.finish_alloc(c, 0x1000, 10, 10);
        let shrink = recorder.start_realloc(0x1000, 1, 1).unwrap();
        let concurrent = recorder.start_alloc(2, 7, false).unwrap();
        recorder.finish_alloc(concurrent, 0x1000, 7, 7);
        recorder.finish_realloc(shrink, 0x2000, 1, 1);
        let s = recorder.snapshot();
        assert!(s.is_valid());
        assert_eq!(s.requested.current, 8);
        assert_eq!(s.requested.peak, 17); // Physical System overlap may peak at 10.
        assert_eq!(s.usable.peak, 17);
    }
    #[test]
    fn allocation_measurement_snapshot_serializes_without_field_mirroring() {
        let allocator = MeasuringSystem::<4>::new();
        let run = allocator.begin(Config::default()).unwrap();
        let snapshot = run.finish();
        let json = serde_json::to_value(snapshot).unwrap();
        assert_eq!(json["phase_order"][0], "unscoped_application_harness_jit");
        assert_eq!(json["phase_order"][3], "resident");
        assert_eq!(json["invalid"], 0);
        assert_eq!(json["requested"]["current"], 0);
        assert_eq!(json["origins"].as_array().unwrap().len(), PHASES);
        assert_eq!(json["usable_enabled"], false);
    }
}
