//! Default-off observations of GC recovery on the calling thread. These hooks
//! do not alter recovery, persistence, admission or collector decisions.
//!
//! A raw addressed-record read is counted after physical range validation and
//! retrieval, before envelope CRC decoding. Repeated reads are deduplicated by
//! the entire portable reference within one scope. This is not a count of
//! distinct application transactions, worker-thread I/O or repeated tracing.

use super::GcPageRef;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::marker::PhantomData;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct Sample {
    pub(crate) gc_record_reads: u64,
    pub(crate) gc_record_bytes: u64,
    pub(crate) unique_gc_records: u64,
    pub(crate) unique_gc_record_bytes: u64,
    pub(crate) repeated_gc_record_reads: u64,
    pub(crate) repeated_gc_record_bytes: u64,
    pub(crate) manifest_scan_steps: u64,
    pub(crate) manifest_scan_work: u64,
    pub(crate) manifest_candidates: u64,
    pub(crate) certificate_groups: u64,
    pub(crate) certificate_frames: u64,
    pub(crate) valid: bool,
}

impl Default for Sample {
    fn default() -> Self {
        Self {
            gc_record_reads: 0,
            gc_record_bytes: 0,
            unique_gc_records: 0,
            unique_gc_record_bytes: 0,
            repeated_gc_record_reads: 0,
            repeated_gc_record_bytes: 0,
            manifest_scan_steps: 0,
            manifest_scan_work: 0,
            manifest_candidates: 0,
            certificate_groups: 0,
            certificate_frames: 0,
            valid: true,
        }
    }
}

#[derive(Default)]
struct State {
    sample: Sample,
    seen: BTreeSet<[u8; GcPageRef::ENCODED_LEN]>,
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
        assert!(active.is_none(), "recovery observation cannot nest");
        *active = Some(State::default());
    });
    Run {
        _same_thread: PhantomData,
    }
}

impl Run {
    pub(crate) fn finish(self) -> Sample {
        ACTIVE.with(|active| active.borrow_mut().take().unwrap().sample)
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        ACTIVE.with(|active| {
            active.borrow_mut().take();
        });
    }
}

fn add(counter: &mut u64, n: u64, valid: &mut bool) {
    match counter.checked_add(n) {
        Some(sum) => *counter = sum,
        None => *valid = false,
    }
}

fn record_identity(key: [u8; GcPageRef::ENCODED_LEN], len: u64, state: &mut State) {
    let sample = &mut state.sample;
    add(&mut sample.gc_record_reads, 1, &mut sample.valid);
    add(&mut sample.gc_record_bytes, len, &mut sample.valid);
    if state.seen.insert(key) {
        add(&mut sample.unique_gc_records, 1, &mut sample.valid);
        add(&mut sample.unique_gc_record_bytes, len, &mut sample.valid);
    } else {
        add(&mut sample.repeated_gc_record_reads, 1, &mut sample.valid);
        add(&mut sample.repeated_gc_record_bytes, len, &mut sample.valid);
    }
}

pub(crate) fn record_gc_read(reference: GcPageRef) {
    ACTIVE.with(|active| {
        if let Some(state) = active.borrow_mut().as_mut() {
            record_identity(reference.encode(), u64::from(reference.len), state);
        }
    });
}

pub(crate) fn manifest_step(work: usize, candidates: usize) {
    ACTIVE.with(|active| {
        if let Some(state) = active.borrow_mut().as_mut() {
            let sample = &mut state.sample;
            add(&mut sample.manifest_scan_steps, 1, &mut sample.valid);
            add(
                &mut sample.manifest_scan_work,
                work as u64,
                &mut sample.valid,
            );
            add(
                &mut sample.manifest_candidates,
                candidates as u64,
                &mut sample.valid,
            );
        }
    });
}

pub(crate) fn certificate_group(frames: usize) {
    ACTIVE.with(|active| {
        if let Some(state) = active.borrow_mut().as_mut() {
            let sample = &mut state.sample;
            add(&mut sample.certificate_groups, 1, &mut sample.valid);
            add(
                &mut sample.certificate_frames,
                frames as u64,
                &mut sample.valid,
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_observer_counts_native_page_reads_but_not_failed_range_validation() {
        use crate::runtime::transaction::durable_gc::page_store::GcPageStore;
        use crate::runtime::transaction::persist::TxDurableLog;
        let directory = tempfile::tempdir().unwrap();
        let mut log = TxDurableLog::create_file_backed(&directory.path().join("log"), 16).unwrap();
        let reference = log
            .gc_page_store(super::super::PAGED_GC_STREAM, 1, 1, 1)
            .unwrap()
            .append_page(b"observer fixture")
            .unwrap();
        let reader = log.gc_page_reader().unwrap();
        let run = begin();
        assert_eq!(reader.read_page(reference).unwrap(), b"observer fixture");
        assert_eq!(reader.read_page(reference).unwrap(), b"observer fixture");
        let mut stale = reference;
        stale.generation += 1;
        assert!(reader.read_page(stale).is_err());
        let sample = run.finish();
        assert!(sample.valid);
        assert_eq!(sample.gc_record_reads, 2);
        assert_eq!(sample.unique_gc_records, 1);
        assert_eq!(sample.repeated_gc_record_reads, 1);
        assert_eq!(sample.gc_record_bytes, 2 * u64::from(reference.len));
        assert_eq!(sample.unique_gc_record_bytes, u64::from(reference.len));
        assert_eq!(sample.repeated_gc_record_bytes, u64::from(reference.len));
    }

    #[test]
    fn recovery_observer_deduplicates_complete_references_and_resets() {
        let run = begin();
        ACTIVE.with(|active| {
            let mut active = active.borrow_mut();
            let state = active.as_mut().unwrap();
            record_identity([0; 80], 100, state);
            record_identity([0; 80], 100, state);
            record_identity([1; 80], 200, state);
        });
        manifest_step(9, 2);
        certificate_group(4);
        let sample = run.finish();
        assert!(sample.valid);
        assert_eq!(sample.gc_record_reads, 3);
        assert_eq!(sample.gc_record_bytes, 400);
        assert_eq!(sample.unique_gc_records, 2);
        assert_eq!(sample.unique_gc_record_bytes, 300);
        assert_eq!(sample.repeated_gc_record_reads, 1);
        assert_eq!(sample.repeated_gc_record_bytes, 100);
        assert_eq!(sample.manifest_scan_steps, 1);
        assert_eq!(sample.manifest_scan_work, 9);
        assert_eq!(sample.manifest_candidates, 2);
        assert_eq!(sample.certificate_groups, 1);
        assert_eq!(sample.certificate_frames, 4);
        let sample = begin().finish();
        assert!(sample.valid);
        assert_eq!(sample.gc_record_reads, 0);
        assert_eq!(sample.manifest_scan_work, 0);
    }

    #[test]
    fn recovery_observer_is_thread_scoped_and_drop_disables_it() {
        let run = begin();
        std::thread::spawn(|| {
            manifest_step(7, 1);
            certificate_group(5);
        })
        .join()
        .unwrap();
        assert_eq!(run.finish().manifest_scan_steps, 0);
        let run = begin();
        manifest_step(1, 1);
        drop(run);
        certificate_group(9);
        assert_eq!(begin().finish().certificate_frames, 0);
    }

    #[test]
    fn recovery_observer_marks_counter_overflow_invalid() {
        let mut state = State::default();
        state.sample.gc_record_bytes = u64::MAX;
        record_identity([0; 80], 1, &mut state);
        assert!(!state.sample.valid);
    }
}
