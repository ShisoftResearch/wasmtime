//! Actual owner-backed linear rollback and typed capture proof. No mocked
//! commit bits or decoded receipt can mint ReconciledLinearCapture here.
use super::*;
#[cfg(feature = "transaction-gc-offset-moving")]
mod final_facts;
mod pgc_tests;
mod region_set_tests;
use crate::runtime::transaction::region_runtime::{
    PersistentGcRegionAdmission, RegionStoreAttachment,
};
use crate::runtime::transaction::{PendingGranuleUndo, TMEMORY_GRANULE_SIZE};
use crate::runtime::vm::block_region::{
    CapturedNonobjects, MappingIoFaultKind, MappingIoFaultTiming, inject_mapping_io_fault,
    io_measurement,
};

struct Fixture {
    _directory: tempfile::TempDir,
    runtime: TransactionRegionRuntime,
    _attachment: RegionStoreAttachment,
    log: TxDurableLog,
    native_alias: FileBackedMemoryBlockRegion,
    memory: TMemory,
    config: TransactionConfig,
    linear_path: std::path::PathBuf,
    log_path: std::path::PathBuf,
}
impl Fixture {
    fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let linear_path = directory.path().join("linear");
        let log_path = directory.path().join("transactions");
        let runtime = TransactionRegionRuntime::default();
        let attachment = runtime.attach_store_for_test();
        let owner = runtime.storage_execution_owner()?;
        let log =
            TxDurableLog::create_file_backed_for_execution(&log_path, 32, None, owner.clone())?;
        let create = TransactionConfig::with_file_backed_tmemory_path(linear_path.clone())?;
        let mut memory = TMemory::new_with_execution_owner(create, 1, Some(1), owner)?;
        memory.commit_range(0, &vec![10; TMEMORY_GRANULE_SIZE])?;
        let config =
            TransactionConfig::with_file_backed_tmemory_existing_path(linear_path.clone())?;
        let native_alias = FileBackedMemoryBlockRegion::open_with_execution_owner(
            &log_path,
            Some(runtime.storage_execution_owner()?),
        )?;
        Ok(Self {
            _directory: directory,
            runtime,
            _attachment: attachment,
            log,
            native_alias,
            memory,
            config,
            linear_path,
            log_path,
        })
    }

    /// The real prepared/bound sink determines actual stream identity before
    /// the publisher writes undo and before the in-place linear mutation.
    fn publish_write(&mut self, txid: u32, bytes: u8, commit: bool, granule: u64) -> Result<u32> {
        let replacement = vec![bytes; TMEMORY_GRANULE_SIZE];
        let undo = self
            .memory
            .prepare_tmemory_undo_record(None, 0, granule, &replacement)?;
        self.publish_undo_and_write(txid, undo, Some((granule, replacement)), commit)
    }
    fn publish_undo_and_write(
        &mut self,
        txid: u32,
        undo: PendingGranuleUndo,
        replacement: Option<(u64, Vec<u8>)>,
        commit: bool,
    ) -> Result<u32> {
        let target = self.log.prepare_publication_target(&self.runtime)?;
        let segment = self.runtime.acquire_log_segment()?;
        let (segment, binding) = target.bind(&self.runtime, segment, txid)?;
        let stream = binding.stream_id();
        {
            let mut sink = self.log.bound_stream_sink(&binding)?;
            let mut publisher = StreamPublisher::new(&mut sink, stream, binding.txid());
            let marker = publisher.publish_tmemory_undo_before_in_place_write(&undo)?;
            if let Some((granule, bytes)) = replacement {
                self.memory.commit_staged_tmemory_granule(granule, &bytes)?;
            }
            if commit {
                publisher.publish_commit_lp(marker)?;
            }
        }
        drop(binding);
        self.runtime.retire_log_segment_pending_cleanup(segment)?;
        Ok(stream)
    }
    fn capture(&mut self) -> Result<(PersistentGcRegionAdmission, CaptureBarrier<'static>)> {
        self.log.bootstrap_publication_allocator(&self.runtime)?;
        let admission = self.runtime.begin_durable_gc_with_policy()?;
        self.runtime.set_durable_gc_pending(true)?;
        let session = self.runtime.begin_capture_session(admission.permit())?;
        let mut preparation = self
            .log
            .begin_control_preparation(admission.permit(), session)?;
        let barrier = preparation.into_capture(admission.permit())?;
        Ok((admission, barrier))
    }
    fn granule(&self) -> Result<Vec<u8>> {
        self.memory.read_committed(0..TMEMORY_GRANULE_SIZE)
    }
    fn assert_excluded(
        &mut self,
        barrier: &CaptureBarrier<'_>,
        reader: &GcPageReader,
    ) -> Result<()> {
        barrier.validate_reader(reader)?;
        ensure!(
            self.runtime.begin_user_transaction_region().is_err(),
            "user admission escaped capture"
        );
        ensure!(
            self.log.prepare_publication_target(&self.runtime).is_err(),
            "publication escaped capture"
        );
        let bytes = std::fs::read(&self.log_path)?;
        let error = self
            .native_alias
            .alloc_log_block(0x2000_0040, 0)
            .unwrap_err();
        ensure!(
            format!("{error:#}").contains("excluded by a capture"),
            "{error:#}"
        );
        ensure!(
            std::fs::read(&self.log_path)? == bytes,
            "native alias changed excluded storage"
        );
        Ok(())
    }
}

#[test]
fn typed_linear_capture_reconciles_real_provisional_undo_and_fences_actual_bytes() -> Result<()> {
    let _measurement = io_measurement::begin();
    let mut f = Fixture::new()?;
    let stream = f.publish_write(11, 99, false, 0)?;
    assert_eq!(f.granule()?, vec![99; TMEMORY_GRANULE_SIZE]);
    let (admission, barrier) = f.capture()?;
    let reader = f.log.gc_page_reader()?;
    let strict_error = CapturedNonobjects::read(&barrier, &reader, 0).unwrap_err();
    assert!(format!("{strict_error:#}").contains("unresolved application transaction"));
    let before = io_measurement::snapshot();
    let proof =
        f.log
            .reconcile_linear_for_capture(&f.runtime, admission.permit(), &barrier, &f.config)?;
    let after = io_measurement::snapshot();
    assert_eq!(proof.rollback_bytes(), TMEMORY_GRANULE_SIZE as u64);
    assert_eq!(
        after.write_successful_bytes - before.write_successful_bytes,
        TMEMORY_GRANULE_SIZE as u64
    );
    assert_eq!(
        after.flush_successful_requested_bytes - before.flush_successful_requested_bytes,
        TMEMORY_GRANULE_SIZE as u64
    );
    assert!(
        after.fence_all_successful_calls + after.fence_data_successful_calls
            > before.fence_all_successful_calls + before.fence_data_successful_calls
    );
    assert_eq!(f.granule()?, vec![10; TMEMORY_GRANULE_SIZE]);
    assert_eq!(
        &std::fs::read(&f.linear_path)?[..TMEMORY_GRANULE_SIZE],
        &vec![10; TMEMORY_GRANULE_SIZE]
    );
    proof.validate(&barrier, &reader)?;
    assert!(
        CapturedNonobjects::read_reconciled(&barrier, &reader, 0, &proof)?
            .payloads()
            .is_empty()
    );
    assert!(
        f.log
            .recover_region_snapshot()?
            .unwrap()
            .application_frontier
            .get(&stream)
            .is_none()
    );
    f.assert_excluded(&barrier, &reader)?;
    Ok(())
}

#[test]
fn typed_linear_capture_unsealed_two_streams_preserve_later_committed_update() -> Result<()> {
    let _measurement = io_measurement::begin();
    let mut f = Fixture::new()?;
    let abandoned = f.publish_write(11, 99, false, 0)?;
    let committed = f.publish_write(12, 50, true, 0)?;
    assert_ne!(abandoned, committed);
    let recovered = f.log.recover_region_snapshot()?.unwrap();
    assert!(recovered.selected_control().is_none());
    assert!(recovered.tmemory_undo_rollbacks.is_empty());
    assert_eq!(
        recovered.application_frontier,
        BTreeMap::from([(committed, 1)])
    );
    let (admission, barrier) = f.capture()?;
    let reader = f.log.gc_page_reader()?;
    assert!(CapturedNonobjects::read(&barrier, &reader, 0).is_err());
    let before = io_measurement::snapshot();
    let proof =
        f.log
            .reconcile_linear_for_capture(&f.runtime, admission.permit(), &barrier, &f.config)?;
    let after = io_measurement::snapshot();
    assert_eq!(proof.rollback_bytes(), 0);
    assert_eq!(after.write_attempted_calls, before.write_attempted_calls);
    assert_eq!(after.flush_attempted_calls, before.flush_attempted_calls);
    assert_eq!(f.granule()?, vec![50; TMEMORY_GRANULE_SIZE]);
    CapturedNonobjects::read_reconciled(&barrier, &reader, 0, &proof)?;
    f.assert_excluded(&barrier, &reader)?;
    Ok(())
}

#[test]
fn typed_linear_capture_malformed_late_undo_preflights_before_any_rollback_write() -> Result<()> {
    let _measurement = io_measurement::begin();
    let mut f = Fixture::new()?;
    f.publish_write(11, 99, false, 0)?;
    // Genuine publisher, valid CRC/body framing; invalid actual rollback extent
    // is a deliberate corruption fixture, not a fictitious commit decision.
    let malformed = PendingGranuleUndo::tmemory(0x1000_0000_0000_0001, 1, vec![7; 3]);
    f.publish_undo_and_write(12, malformed, None, false)?;
    let (admission, barrier) = f.capture()?;
    let reader = f.log.gc_page_reader()?;
    let bytes = std::fs::read(&f.linear_path)?;
    let log_bytes = std::fs::read(&f.log_path)?;
    let before = io_measurement::snapshot();
    let error = f
        .log
        .reconcile_linear_for_capture(&f.runtime, admission.permit(), &barrier, &f.config)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("rollback length differs"),
        "{error:#}"
    );
    let after = io_measurement::snapshot();
    assert_eq!(after.write_attempted_calls, before.write_attempted_calls);
    assert_eq!(after.flush_attempted_calls, before.flush_attempted_calls);
    assert_eq!(
        after.fence_all_attempted_calls,
        before.fence_all_attempted_calls
    );
    assert_eq!(
        after.fence_data_attempted_calls,
        before.fence_data_attempted_calls
    );
    assert_eq!(std::fs::read(&f.linear_path)?, bytes);
    assert_eq!(std::fs::read(&f.log_path)?, log_bytes);
    assert_eq!(f.granule()?, vec![99; TMEMORY_GRANULE_SIZE]);
    f.assert_excluded(&barrier, &reader)?;
    Ok(())
}

#[test]
fn typed_linear_capture_proof_rejects_another_actual_backing() -> Result<()> {
    let mut first = Fixture::new()?;
    first.publish_write(11, 99, false, 0)?;
    let (admission, barrier) = first.capture()?;
    let proof = first.log.reconcile_linear_for_capture(
        &first.runtime,
        admission.permit(),
        &barrier,
        &first.config,
    )?;
    let mut second = Fixture::new()?;
    let (_other_admission, other_barrier) = second.capture()?;
    let other_reader = second.log.gc_page_reader()?;
    let error = proof.validate(&other_barrier, &other_reader).unwrap_err();
    assert!(
        format!("{error:#}").contains("belongs to another capture"),
        "{error:#}"
    );
    assert!(CapturedNonobjects::read_reconciled(&other_barrier, &other_reader, 0, &proof).is_err());
    second.assert_excluded(&other_barrier, &other_reader)?;
    assert_eq!(first.granule()?, vec![10; TMEMORY_GRANULE_SIZE]);
    assert_eq!(second.granule()?, vec![10; TMEMORY_GRANULE_SIZE]);
    Ok(())
}

#[test]
fn typed_linear_capture_actual_mapping_failures_mint_no_proof_and_keep_aliases_excluded()
-> Result<()> {
    let _measurement = io_measurement::begin();
    for kind in [
        MappingIoFaultKind::Write,
        MappingIoFaultKind::Flush,
        MappingIoFaultKind::FenceData,
    ] {
        for timing in [MappingIoFaultTiming::Before, MappingIoFaultTiming::After] {
            let mut f = Fixture::new()?;
            f.publish_write(11, 99, false, 0)?;
            let (admission, barrier) = f.capture()?;
            let reader = f.log.gc_page_reader()?;
            let key = StorageBackingPin::open_existing(&f.linear_path)?
                .key()
                .clone();
            let fault = inject_mapping_io_fault(key, kind, 1, timing);
            let error = f
                .log
                .reconcile_linear_for_capture(&f.runtime, admission.permit(), &barrier, &f.config)
                .unwrap_err();
            assert!(
                format!("{error:#}").contains("injected actual mapping"),
                "{kind:?} {timing:?}: {error:#}"
            );
            // Before-write fails with 99 still visible. Other failures include
            // a real rollback write; a lost flush/fence acknowledgment still
            // cannot mint a proof or release the same capture/session exclusion.
            let expected =
                if kind == MappingIoFaultKind::Write && timing == MappingIoFaultTiming::Before {
                    99
                } else {
                    10
                };
            assert_eq!(f.granule()?, vec![expected; TMEMORY_GRANULE_SIZE]);
            f.assert_excluded(&barrier, &reader)?;
            assert!(CapturedNonobjects::read(&barrier, &reader, 0).is_err());
            drop(fault);
            // Resolve uncertainty by an actual successful repeat under the
            // still-held authority, never by converting the failed Result.
            let proof = f.log.reconcile_linear_for_capture(
                &f.runtime,
                admission.permit(),
                &barrier,
                &f.config,
            )?;
            assert_eq!(proof.rollback_bytes(), TMEMORY_GRANULE_SIZE as u64);
            assert_eq!(f.granule()?, vec![10; TMEMORY_GRANULE_SIZE]);
            proof.validate(&barrier, &reader)?;
            CapturedNonobjects::read_reconciled(&barrier, &reader, 0, &proof)?;
            f.assert_excluded(&barrier, &reader)?;
        }
    }
    Ok(())
}

#[test]
fn typed_linear_capture_reuses_read_phase_across_calls_but_not_a_fresh_capture() -> Result<()> {
    let mut f = Fixture::new()?;
    f.publish_write(11, 50, true, 0)?;
    let (admission, barrier) = f.capture()?;
    let reader = f.log.gc_page_reader()?;
    let proof =
        f.log
            .reconcile_linear_for_capture(&f.runtime, admission.permit(), &barrier, &f.config)?;
    assert_eq!(proof.rollback_bytes(), 0);
    // Model distinct read subphases using the same still-owned barrier. The
    // proof retains exact endpoints rather than accepting caller projections.
    for _ in 0..3 {
        proof.validate(&barrier, &reader)?;
        CapturedNonobjects::read_reconciled(&barrier, &reader, 0, &proof)?;
    }
    let (&(scope, stream), endpoint) = proof.endpoints.iter().next().unwrap();
    proof.validate_application_endpoint(scope, stream, endpoint)?;
    let mut wrong_endpoint = endpoint.clone();
    wrong_endpoint.next_txid += 1;
    assert!(
        proof
            .validate_application_endpoint(scope, stream, &wrong_endpoint)
            .is_err()
    );
    let revision = barrier.revision(0)?;
    drop(barrier);
    let fresh = CaptureBarrier::acquire(&f.runtime, admission.permit(), &reader)?;
    assert_eq!(fresh.revision(0)?, revision);
    assert!(proof.validate(&fresh, &reader).is_err());
    assert!(CapturedNonobjects::read_reconciled(&fresh, &reader, 0, &proof).is_err());
    Ok(())
}

fn bound_final_facts(
    reader: &GcPageReader,
    barrier: &CaptureBarrier<'_>,
) -> Result<CompleteFinalCaptureFacts> {
    use crate::runtime::transaction::durable_gc::ReadBudget;
    use crate::runtime::vm::block_region::FinalCaptureObservationCursor;
    let mut cursor = FinalCaptureObservationCursor::new(reader.clone(), barrier)?;
    for _ in 0..100_000 {
        let progress = cursor.step(barrier, ReadBudget { bytes: 56, work: 3 })?;
        assert!(progress.bytes <= 56 && progress.work <= 3);
        assert!(progress.done || progress.bytes > 0 || progress.work > 0);
        if progress.done {
            return cursor.finish();
        }
    }
    bail!("finite bound final-facts fixture did not complete")
}

#[test]
fn paired_final_capture_matches_legacy_projection_and_rejects_wrong_current_reader() -> Result<()> {
    use core::cell::Cell;
    let mut f = Fixture::new()?;
    f.publish_write(11, 50, true, 0)?;
    super::super::test_support::publish_raw_publications_for_test(
        &mut f.log,
        7,
        1,
        &[PendingPublication::persistent_global_root(3, 1, [None])?],
    )?;
    let (admission, barrier) = f.capture()?;
    let reader = f.log.gc_page_reader()?;
    let facts = bound_final_facts(&reader, &barrier)?;
    let proof = f.log.reconcile_linear_from_observation(
        &f.runtime,
        admission.permit(),
        &barrier,
        &f.config,
        barrier.read_observation(&reader)?,
        facts,
    )?;
    let legacy =
        f.log
            .reconcile_linear_for_capture(&f.runtime, admission.permit(), &barrier, &f.config)?;
    assert!(proof.has_final_facts());
    assert!(!legacy.has_final_facts());
    let typed = CapturedNonobjects::read_reconciled(&barrier, &reader, 0, &proof)?;
    let old = CapturedNonobjects::read_reconciled(&barrier, &reader, 0, &legacy)?;
    assert_eq!(typed.selected_batch(), old.selected_batch());
    assert_eq!(typed.payloads(), old.payloads());
    assert_eq!(
        typed.payloads().len(),
        1,
        "real nullable root was not projected"
    );
    let error = proof
        .with_fresh::<()>(&barrier, &reader, |_| {
            bail!("deliberate final-facts consumer error")
        })
        .unwrap_err();
    assert!(format!("{error:#}").contains("deliberate final-facts consumer error"));
    proof.validate(&barrier, &reader)?;

    let foreign = Fixture::new()?;
    let foreign_reader = foreign.log.gc_page_reader()?;
    let called = Cell::new(false);
    let image = std::fs::read(&f.log_path)?;
    let measurement = io_measurement::begin();
    assert!(
        proof
            .with_fresh(&barrier, &foreign_reader, |_| {
                called.set(true);
                Ok(())
            })
            .is_err()
    );
    assert!(!called.get(), "wrong current reader reached typed consumer");
    assert!(CapturedNonobjects::read_reconciled(&barrier, &foreign_reader, 0, &proof).is_err());
    let io = io_measurement::snapshot();
    drop(measurement);
    assert_eq!(io.write_attempted_calls, 0);
    assert_eq!(io.flush_attempted_calls, 0);
    assert_eq!(
        io.fence_all_attempted_calls + io.fence_data_attempted_calls,
        0
    );
    assert_eq!(std::fs::read(&f.log_path)?, image);
    Ok(())
}

#[test]
fn paired_final_capture_checks_read_phase_after_consumer_error_and_before_entry() -> Result<()> {
    use crate::runtime::vm::block_region::rewrite_same_bytes_for_capture_for_test;
    use core::cell::Cell;
    for registration in [false, true] {
        let mut f = Fixture::new()?;
        f.publish_write(11, 50, true, 0)?;
        // The registration fixture plans against this actual alias inventory.
        f.native_alias.refresh_from_image()?;
        let (admission, mut barrier) = f.capture()?;
        let reader = f.log.gc_page_reader()?;
        let facts = bound_final_facts(&reader, &barrier)?;
        let proof = f.log.reconcile_linear_from_observation(
            &f.runtime,
            admission.permit(),
            &barrier,
            &f.config,
            barrier.read_observation(&reader)?,
            facts,
        )?;
        let image = std::fs::read(&f.log_path)?;
        let called = Cell::new(false);
        if !registration {
            rewrite_same_bytes_for_capture_for_test(&mut f.native_alias, &mut barrier)?;
            assert_eq!(std::fs::read(&f.log_path)?, image);
        }
        let measurement = io_measurement::begin();
        let error = proof
            .with_fresh::<()>(&barrier, &reader, |_| {
                called.set(true);
                // Registration uses the real native plan path and an immutable
                // barrier borrow, so it can invalidate during this callback.
                barrier.register_frame_plan_for_test(&f.native_alias)?;
                bail!("deliberate final-facts consumer error")
            })
            .unwrap_err();
        let io = io_measurement::snapshot();
        drop(measurement);
        assert_eq!(called.get(), registration);
        assert!(
            format!("{error:#}").contains(
                "capture read observation invalidated by preparation or control registration"
            ),
            "{error:#}"
        );
        assert_eq!(io.write_attempted_calls, 0);
        assert_eq!(io.flush_attempted_calls, 0);
        assert_eq!(
            io.fence_all_attempted_calls + io.fence_data_attempted_calls,
            0
        );
        assert_eq!(std::fs::read(&f.log_path)?, image);
        assert!(proof.validate(&barrier, &reader).is_err());
    }
    Ok(())
}

#[test]
fn typed_linear_capture_log_path_and_hardlink_rollback_aliases_fail_before_writes() -> Result<()> {
    let _measurement = io_measurement::begin();
    for hardlink in [false, true] {
        let mut f = Fixture::new()?;
        f.publish_write(11, 99, false, 0)?;
        let path = if hardlink {
            let alias = f._directory.path().join("log-as-linear");
            std::fs::hard_link(&f.log_path, &alias)?;
            alias
        } else {
            f.log_path.clone()
        };
        let config = TransactionConfig::with_file_backed_tmemory_existing_path(path)?;
        let (admission, barrier) = f.capture()?;
        let reader = f.log.gc_page_reader()?;
        let before_bytes = std::fs::read(&f.log_path)?;
        let before = io_measurement::snapshot();
        let error = f
            .log
            .reconcile_linear_for_capture(&f.runtime, admission.permit(), &barrier, &config)
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("linear storage overlaps transaction-log backing"),
            "{error:#}"
        );
        let after = io_measurement::snapshot();
        assert_eq!(after.write_attempted_calls, before.write_attempted_calls);
        assert_eq!(after.flush_attempted_calls, before.flush_attempted_calls);
        assert_eq!(
            after.fence_all_attempted_calls,
            before.fence_all_attempted_calls
        );
        assert_eq!(
            after.fence_data_attempted_calls,
            before.fence_data_attempted_calls
        );
        assert_eq!(std::fs::read(&f.log_path)?, before_bytes);
        assert_eq!(f.granule()?, vec![99; TMEMORY_GRANULE_SIZE]);
        f.assert_excluded(&barrier, &reader)?;
        // Refused linear reconciliation did not mutate the observed log, so
        // the same live barrier still has a genuine read-only observation.
        barrier
            .read_observation(&reader)?
            .validate(&barrier, &reader)?;
    }
    Ok(())
}
