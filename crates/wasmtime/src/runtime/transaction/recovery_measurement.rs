//! Default-off observations of GC recovery with explicit worker propagation. These hooks
//! do not alter recovery, persistence, admission or collector decisions.
//!
//! A raw addressed-record read is counted after physical range validation and
//! retrieval, before envelope CRC decoding. Repeated reads are deduplicated by
//! the entire portable reference within one scope. This is not a count of
//! distinct application transactions or repeated graph tracing.

use super::GcPageRef;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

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
    pub(crate) native: NativeWork,
    pub(crate) native_coverage: NativeCoverage,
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
            native: NativeWork::default(),
            native_coverage: NativeCoverage {
                version: 1,
                scope: "native_log_entry_retrievals_and_replay_work",
                status: "complete_for_labeled_sources_in_explicit_context",
                interval: "begin_finish",
                entry_sources: &[
                    "bulk_log_entries",
                    "addressed_log_entry",
                    "committed_cursor_raw_entry",
                ],
                worker_context: "calling_thread_and_explicit_token_descendants",
                exclusions: &[
                    "headers_and_nonentry_physical_io",
                    "work_outside_observation_interval",
                    "unpropagated_threads",
                    "original_gc_graph_tracing",
                ],
            },
            valid: true,
        }
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct NativeCoverage {
    pub(crate) version: u32,
    pub(crate) scope: &'static str,
    pub(crate) status: &'static str,
    pub(crate) interval: &'static str,
    pub(crate) entry_sources: &'static [&'static str],
    pub(crate) worker_context: &'static str,
    pub(crate) exclusions: &'static [&'static str],
}

/// The run header can emit this descriptor without starting an observation.
pub(crate) fn coverage() -> serde_json::Value {
    serde_json::to_value(Sample::default().native_coverage).unwrap()
}

/// Work visits, never distinct application transactions. Cursor reads include
/// classification and emission rereads, retries, and failed passes. CRC-valid
/// means an observer CRC match on a retrieved entry only, not payload or
/// transaction validity. Publication reduction counts TObjectPub metadata offered to ordinary or selected-control
/// winner reduction. Successful scalar and bulk entry retrievals include
/// endpoint/control/boundary reads. Failed retrievals contribute no entry;
/// prior successful entries in a failed bulk load remain counted. Header reads,
/// physical bytes, and original GC graph tracing are not measured. Parent
/// cohort threads require token propagation at their own spawn boundary.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub(crate) struct NativeWork {
    pub(crate) ordinary_stream_visits: u64,
    /// Cursor constructions, including metadata prepasses and suffix cursors.
    pub(crate) cursor_instances: u64,
    /// Explicit token entries with an active observation, including nested workers.
    pub(crate) propagated_scope_entries: u64,
    /// Successfully retrieved/decoded entries from bulk log loads, even if
    /// replay stops at an earlier corrupt entry in the returned batch.
    pub(crate) ordinary_entry_visits: u64,
    /// Ordinary replay entries actually reached by its validation loop.
    pub(crate) ordinary_examined_entry_visits: u64,
    /// Successful scalar log-entry retrievals, including endpoint, control
    /// attempts, provenance and boundary revalidation (not unique entries).
    pub(crate) addressed_entry_visits: u64,
    /// Successful scalar retrievals reached by validate_endpoint's entry loop.
    pub(crate) endpoint_entry_visits: u64,
    /// Successful scalar retrievals in selected PGC supersession checks.
    pub(crate) supersession_entry_visits: u64,
    /// Successful scalar retrievals in shared control/carrier attempt inventory.
    pub(crate) control_attempt_entry_visits: u64,
    pub(crate) cursor_entry_visits: u64,
    /// Retrieved entries whose CRC matches, checked by the observer. Counts
    /// visits, including bulk entries never reached by the replay loop.
    pub(crate) entry_crc_validations: u64,
    pub(crate) unique_physical_entries: u64,
    pub(crate) repeated_physical_entry_visits: u64,
    /// Non-GC final LPs reached by ordinary replay, before reducing their
    /// committed entries. A later payload/reduction failure retains this work.
    pub(crate) ordinary_application_commit_visits: u64,
    /// Completed cursor commit callbacks (may include maintenance streams).
    pub(crate) cursor_commit_visits: u64,
    pub(crate) publication_reduction_visits: u64,
    /// ResidentWinnerBuilder::push_with_origin attempts/successful returns,
    /// including identical duplicate visits; no claim of unique publications.
    pub(crate) winner_reduction_attempts: u64,
    pub(crate) winner_reduction_successes: u64,
    /// TObjectPub entries successfully emitted to cursor consumers, across passes.
    pub(crate) cursor_publication_visits: u64,
    /// Successful final-LP commit callbacks whose final entry has non-GC role.
    pub(crate) cursor_application_commit_visits: u64,
    /// Complete application transactions successfully emitted by raw classifier.
    pub(crate) classified_application_commit_visits: u64,
    /// Selected-control application commits incorporated in the frontier.
    pub(crate) selected_application_commit_visits: u64,
    /// Nonobject metadata insert attempts/successes, ordinary and carried,
    /// including identical duplicates and merge passes.
    pub(crate) nonobject_reduction_visits: u64,
    pub(crate) nonobject_reduction_successes: u64,
    /// Selected root/size facts routed into NonobjectFacts, including carried
    /// values without body I/O; each loop item contributes an attempt.
    pub(crate) nonobject_materialization_attempts: u64,
    pub(crate) nonobject_materialization_successes: u64,
    /// Candidates examined by groups/retained-selected metadata reduction loops.
    pub(crate) candidate_visits: u64,
    /// materialize_one body validation attempts/successes, excluding diagnostics.
    pub(crate) hydration_attempts: u64,
    pub(crate) hydration_successes: u64,
    /// ObjectCandidate::validate_materialize calls and successful returns,
    /// including diagnostic and retained-reader calls during this run.
    pub(crate) materialization_attempts: u64,
    pub(crate) materialization_successes: u64,
}

#[derive(Default)]
struct State {
    sample: Sample,
    entries: BTreeSet<([u64; 2], u32, u32, u32, u32)>,
    seen: BTreeSet<[u8; GcPageRef::ENCODED_LEN]>,
}

std::thread_local! {
    static ACTIVE: RefCell<Option<Arc<Mutex<State>>>> = const { RefCell::new(None) };
}

pub(crate) struct Run {
    _same_thread: PhantomData<Rc<()>>,
}

pub(crate) fn begin() -> Run {
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        assert!(active.is_none(), "recovery observation cannot nest");
        *active = Some(Arc::new(Mutex::new(State::default())));
    });
    Run {
        _same_thread: PhantomData,
    }
}

impl Run {
    pub(crate) fn finish(self) -> Sample {
        ACTIVE.with(|active| {
            let shared = active.borrow_mut().take().unwrap();
            let mut state = shared.lock().unwrap();
            // All propagated worker guards must have exited before finish.
            if Arc::strong_count(&shared) != 1 {
                state.sample.valid = false;
            }
            let n = state.sample.native;
            let retrieved = n
                .ordinary_entry_visits
                .checked_add(n.cursor_entry_visits)
                .and_then(|total| total.checked_add(n.addressed_entry_visits));
            let identified = n
                .unique_physical_entries
                .checked_add(n.repeated_physical_entry_visits);
            state.sample.valid &= retrieved
                .is_some_and(|total| identified == Some(total) && n.entry_crc_validations <= total)
                && n.hydration_successes <= n.hydration_attempts
                && n.materialization_successes <= n.materialization_attempts
                && n.winner_reduction_successes <= n.winner_reduction_attempts
                && n.nonobject_reduction_successes <= n.nonobject_reduction_visits
                && n.nonobject_materialization_successes <= n.nonobject_materialization_attempts
                && n.ordinary_examined_entry_visits <= n.ordinary_entry_visits
                && n.cursor_application_commit_visits <= n.cursor_commit_visits
                && state
                    .sample
                    .unique_gc_records
                    .checked_add(state.sample.repeated_gc_record_reads)
                    == Some(state.sample.gc_record_reads)
                && state
                    .sample
                    .unique_gc_record_bytes
                    .checked_add(state.sample.repeated_gc_record_bytes)
                    == Some(state.sample.gc_record_bytes);
            state.sample
        })
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        ACTIVE.with(|active| {
            active.borrow_mut().take();
        });
    }
}

/// Explicitly propagate only to recovery-owned closures. No process-global
/// observer is installed; unrelated test threads remain unobserved.
#[derive(Clone)]
pub(crate) struct Token(Option<Arc<Mutex<State>>>);
pub(crate) fn token() -> Token {
    Token(ACTIVE.with(|active| active.borrow().clone()))
}
pub(crate) struct Entered(Option<Arc<Mutex<State>>>, PhantomData<Rc<()>>);
impl Token {
    pub(crate) fn enter(self) -> Entered {
        let entered = Entered(ACTIVE.with(|active| active.replace(self.0)), PhantomData);
        native(|n, valid| increment(&mut n.propagated_scope_entries, valid));
        entered
    }
}
impl Drop for Entered {
    fn drop(&mut self) {
        ACTIVE.with(|active| {
            active.replace(self.0.take());
        });
    }
}

pub(crate) fn native(update: impl FnOnce(&mut NativeWork, &mut bool)) {
    ACTIVE.with(|active| {
        if let Some(shared) = active.borrow().as_ref() {
            let mut state = shared.lock().unwrap();
            let sample = &mut state.sample;
            update(&mut sample.native, &mut sample.valid);
        }
    });
}
pub(crate) fn increment(counter: &mut u64, valid: &mut bool) {
    add(counter, 1, valid);
}

/// Physical identity: storage incarnation, stream, block, generation, entry.
/// A CRC failure still contributes an examined entry; no payload identity is
/// inferred. Cursor and ordinary passes share this deduplication domain.
pub(crate) fn is_active() -> bool {
    ACTIVE.with(|active| active.borrow().is_some())
}

pub(crate) fn entry(identity: ([u64; 2], u32, u32, u32, u32), cursor: bool, crc_valid: bool) {
    retrieved_entry(identity, if cursor { 1 } else { 0 }, crc_valid);
}
pub(crate) fn addressed_entry(identity: ([u64; 2], u32, u32, u32, u32), crc_valid: bool) {
    retrieved_entry(identity, 2, crc_valid);
}
fn retrieved_entry(identity: ([u64; 2], u32, u32, u32, u32), source: u8, crc_valid: bool) {
    ACTIVE.with(|active| {
        if let Some(shared) = active.borrow().as_ref() {
            let mut state = shared.lock().unwrap();
            let unique = state.entries.insert(identity);
            let sample = &mut state.sample;
            let n = &mut sample.native;
            add(
                match source {
                    0 => &mut n.ordinary_entry_visits,
                    1 => &mut n.cursor_entry_visits,
                    2 => &mut n.addressed_entry_visits,
                    _ => unreachable!(),
                },
                1,
                &mut sample.valid,
            );
            add(
                if unique {
                    &mut n.unique_physical_entries
                } else {
                    &mut n.repeated_physical_entry_visits
                },
                1,
                &mut sample.valid,
            );
            if crc_valid {
                add(&mut n.entry_crc_validations, 1, &mut sample.valid);
            }
        }
    });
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
        if let Some(shared) = active.borrow().as_ref() {
            let mut locked = shared.lock().unwrap();
            let state = &mut *locked;
            record_identity(reference.encode(), u64::from(reference.len), state);
        }
    });
}

pub(crate) fn manifest_step(work: usize, candidates: usize) {
    ACTIVE.with(|active| {
        if let Some(shared) = active.borrow().as_ref() {
            let mut locked = shared.lock().unwrap();
            let state = &mut *locked;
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
        if let Some(shared) = active.borrow().as_ref() {
            let mut locked = shared.lock().unwrap();
            let state = &mut *locked;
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
    use std::vec::Vec;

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
            let mut locked = active.as_mut().unwrap().lock().unwrap();
            let state = &mut *locked;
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
    fn propagated_workers_retain_failed_work_and_deduplicate_across_threads() {
        let run = begin();
        let inherited = token();
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for _ in 0..4 {
                let inherited = inherited.clone();
                handles.push(scope.spawn(move || -> Result<(), ()> {
                    let _entered = inherited.enter();
                    entry(([1, 2], 7, 8, 9, 0), true, true);
                    entry(([1, 2], 7, 8, 9, 1), true, false);
                    manifest_step(3, 1);
                    Err(())
                }));
            }
            for handle in handles {
                assert_eq!(handle.join().unwrap(), Err(()));
            }
        });
        drop(inherited);
        let sample = run.finish();
        assert!(sample.valid);
        assert_eq!(sample.native.cursor_entry_visits, 8);
        assert_eq!(sample.native.entry_crc_validations, 4);
        assert_eq!(sample.native.unique_physical_entries, 2);
        assert_eq!(sample.native.repeated_physical_entry_visits, 6);
        assert_eq!(sample.manifest_scan_work, 12);
    }

    #[test]
    fn finish_with_outstanding_token_is_invalid_and_late_work_is_isolated() {
        let run = begin();
        let inherited = token();
        assert!(!run.finish().valid);
        std::thread::spawn(move || {
            let _entered = inherited.enter();
            manifest_step(10, 1);
        })
        .join()
        .unwrap();
        assert_eq!(begin().finish().manifest_scan_work, 0);
    }

    #[test]
    fn coverage_descriptor_matches_sample_and_preserves_typed_native_work() {
        let sample = begin().finish();
        let encoded = serde_json::to_value(sample).unwrap();
        assert_eq!(coverage(), encoded["native_coverage"]);
        assert_eq!(encoded["native_coverage"]["version"], 1);
        assert_eq!(
            encoded["native_coverage"]["entry_sources"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert!(
            encoded["native"]
                .as_object()
                .unwrap()
                .values()
                .all(|v| v.as_u64().is_some())
        );
    }

    #[test]
    fn recovery_observer_marks_counter_overflow_invalid() {
        let mut state = State::default();
        state.sample.gc_record_bytes = u64::MAX;
        record_identity([0; 80], 1, &mut state);
        assert!(!state.sample.valid);
    }
}
