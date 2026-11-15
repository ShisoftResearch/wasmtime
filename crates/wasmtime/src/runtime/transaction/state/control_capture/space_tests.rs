//! Actual State GC capacity refusal after successful checkpoint A. All filling
//! uses the primary preparation writer before transfer to B's final barrier.
//! Refusal is not completion, and no artificial allocator metadata is installed.
use super::*;
use crate::runtime::transaction::persist::{GC_RELOCATION_STREAM, read_gc_object_record_in_view};
use crate::runtime::transaction::state::{
    PagedPostmark, TransactionPersistentGcConfig, TransactionState,
};
use crate::runtime::vm::block_region::{
    ControlSpaceDeficit, ValidatedControlBundle, io_measurement,
};

fn selected(log: &TxDurableLog) -> Result<ValidatedControlBundle> {
    ValidatedControlBundle::read_selected(&log.gc_page_reader()?, 0)?
        .context("space fixture lost its selected checkpoint")
}

fn selected_fixture_handle(raw: u32) -> wasmtime_environ::TransactionRefBits {
    #[cfg(feature = "transaction-address-offset")]
    {
        crate::runtime::transaction::direct_address::DirectRef::Volatile(raw)
            .as_raw()
            .unwrap()
    }
    #[cfg(not(feature = "transaction-address-offset"))]
    {
        raw
    }
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn actual_state_capacity_refusal_is_zero_io_retains_cycle_and_cold_roots() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("state-capacity");
    let checkpoint;
    let certificates;
    let stalled_epoch;
    {
        let runtime = TransactionRegionRuntime::default();
        let mut log = TxDurableLog::create_file_backed_for_execution(
            &path,
            64,
            None,
            runtime.storage_execution_owner()?,
        )?;
        seed(&mut log)?;
        // Both survivors are genuine durable roots, including on cold restart.
        publish(
            &mut log,
            PendingPublication::persistent_global_root(1, 1, [Some(2)])?,
            4,
        )?;
        let mut objects = {
            // Bootstrap before State acquires its own sole attachment, then
            // release this temporary attachment before handing it the runtime.
            let _bootstrap = runtime.attach_store();
            install(&mut log, &runtime)?
        };
        let aliases = [1, 2].map(|id| {
            objects
                .transaction_ref_handle_for_object_id(ObjectId { object_index: id })
                .unwrap()
        });
        let mut state = TransactionState::default();
        // State owns the sole Store attachment. Do not add a fixture attachment
        // which would turn this into shared-Store admission backpressure.
        state.set_shared_region_runtime(Some(runtime.clone()));
        state.durable_log = log;
        let storage = TransactionConfig::default();
        let full = TransactionPersistentGcConfig::default();
        let first = state.durable_persistent_gc(
            &mut objects,
            aliases
                .iter()
                .copied()
                .map(selected_fixture_handle)
                .collect(),
            full,
            &storage,
        )?;
        assert!(first.complete);
        let authority = selected(&state.durable_log)?;
        checkpoint = authority.id();
        certificates = authority
            .copies()
            .map(|w| *w.certificate())
            .collect::<Vec<_>>();
        assert_eq!(certificates.len(), 2);
        // Compare against the actual persisted selected-format records, not
        // the publisher's draft IR (direct records have a distinct ABI).
        let source_bytes = certificates
            .iter()
            .map(|certificate| {
                state.durable_log.gc_page_reader()?.with_region_view(
                    certificate.replacement.region,
                    |view| {
                        read_gc_object_record_in_view(
                            view,
                            view.storage_incarnation()?,
                            certificate.replacement,
                        )
                    },
                )
            })
            .collect::<Result<Vec<_>>>()?;
        let finite_file_length = std::fs::metadata(&path)?.len();

        // All B tracing/publication precedes this window. Existing survivors
        // now have genuine certificates, so B can validate/reuse without space.
        let one = TransactionPersistentGcConfig {
            max_slices: Some(1),
            ..full
        };
        let mut reached_primary_preparation = false;
        for _ in 0..10_000 {
            let progress = state.durable_persistent_gc(
                &mut objects,
                aliases
                    .iter()
                    .copied()
                    .map(selected_fixture_handle)
                    .collect(),
                one,
                &storage,
            )?;
            assert!(!progress.complete);
            if state.paged_gc.as_ref().is_some_and(|cycle| {
                cycle.postmark == PagedPostmark::Control
                    && matches!(cycle.control, Some(ControlCaptureCycle::Preparing(_)))
            }) {
                reached_primary_preparation = true;
                break;
            }
        }
        assert!(reached_primary_preparation);
        stalled_epoch = state.paged_gc.as_ref().unwrap().collector.epoch();
        assert!(stalled_epoch > first.epoch);

        // Genuine empty GCRL object-data chunk headers, not raw role bytes or
        // fabricated Free/used counters. The helper allocates+flushes+fences on
        // the real primary while its normal preparation grant is still live.
        let permit = runtime.begin_durable_gc_for_test()?;
        let mut filled = 0;
        let mut exhausted = false;
        for _ in 0..64 {
            match state.durable_log.force_gc_stream_rollover_for_test(
                GC_RELOCATION_STREAM,
                false,
                true,
            ) {
                Ok(()) => filled += 1,
                Err(error) => {
                    assert!(
                        format!("{error:#}").contains("out of contiguous chunks"),
                        "scratch fill failed for a reason other than capacity: {error:#}"
                    );
                    exhausted = true;
                    break;
                }
            }
        }
        assert!(
            filled > 0 && exhausted,
            "fixture did not consume finite free capacity"
        );
        drop(permit);
        assert!(runtime.begin_user_transaction_region().is_err());
        let before = std::fs::read(&path)?;
        let sources = [1, 2].map(|id| {
            runtime
                .persistent_object_directory_entry(ObjectId { object_index: id })
                .unwrap()
                .unwrap()
        });

        // Include all validation/encoding/reserve attempts after filling in one
        // new measurement guard. No preparation/publication write may escape.
        let mut refusals = 0;
        let mut reused = 0;
        let mut copied = 0;
        {
            let _measurement = io_measurement::begin();
            for _ in 0..10_000 {
                match state.durable_persistent_gc(
                    &mut objects,
                    aliases
                        .iter()
                        .copied()
                        .map(selected_fixture_handle)
                        .collect(),
                    one,
                    &storage,
                ) {
                    Ok(progress) => {
                        assert!(!progress.complete);
                        copied += progress.copied_objects;
                        reused += progress.reused_copy_certificates;
                    }
                    Err(error) => {
                        let deficit =
                            error
                                .downcast_ref::<ControlSpaceDeficit>()
                                .with_context(|| {
                                    format!("expected typed capacity refusal, got {error:#}")
                                })?;
                        assert_eq!(deficit.scope.region, 0);
                        assert!(deficit.required_contiguous_blocks > 0);
                        refusals += 1;
                        let cycle = state
                            .paged_gc
                            .as_ref()
                            .context("space refusal discarded GC cycle")?;
                        assert_eq!(cycle.collector.epoch(), stalled_epoch);
                        assert!(cycle.collector.complete());
                        assert!(!cycle.cleanup_done);
                        assert!(cycle.control.as_ref().unwrap().is_finalizing());
                        assert!(!state.gc_maintenance_replay);
                        assert_eq!(selected(&state.durable_log)?.id(), checkpoint);
                        assert!(runtime.begin_user_transaction_region().is_err());
                        // These real permits start AFTER State released its
                        // own. Denial thus depends on retained pending/session,
                        // not a leftover gc_active bit or fabricated authority.
                        let admitted = runtime.begin_durable_gc_for_test()?;
                        for (index, &id) in [1, 2].iter().enumerate() {
                            assert_eq!(
                                objects.known_object_id_for_transaction_ref_handle(aliases[index]),
                                Some(ObjectId { object_index: id })
                            );
                            let current = runtime
                                .persistent_object_directory_entry(ObjectId { object_index: id })?
                                .unwrap();
                            assert!(same_source(&current, &sources[index]));
                            let certificate = &certificates[index];
                            state.durable_log.gc_page_reader()?.with_region_view(
                                certificate.replacement.region,
                                |view| {
                                    let bytes = read_gc_object_record_in_view(
                                        view,
                                        view.storage_incarnation()?,
                                        certificate.replacement,
                                    )?;
                                    assert_eq!(bytes, source_bytes[index]);
                                    Ok(())
                                },
                            )?;
                        }
                        drop(admitted);
                        assert!(runtime.begin_user_transaction_region().is_err());
                        if refusals == 3 {
                            break;
                        }
                    }
                }
            }
            let measured = io_measurement::snapshot();
            assert_eq!(measured.write_attempted_calls, 0);
            assert_eq!(measured.flush_attempted_calls, 0);
            assert_eq!(measured.fence_data_attempted_calls, 0);
            assert_eq!(measured.fence_all_attempted_calls, 0);
        }
        assert_eq!(refusals, 3);
        assert_eq!(copied, 0);
        assert_eq!(reused, 2);
        assert_eq!(std::fs::read(&path)?, before);
        assert_eq!(std::fs::metadata(&path)?.len(), finite_file_length);
        // Final reservation never succeeded, hence no control write started.
        // Drop the real blocked State; no unchecked pending reset is performed.
        drop(state);
        drop(objects);
        drop(runtime);
    }
    // Every original mapping, source wrapper, owner and capture session is gone.
    // A remains authority and the uncovered B progress remains valid evidence.
    let runtime = TransactionRegionRuntime::default();
    let _attachment = runtime.attach_store();
    let mut reopened =
        TxDurableLog::open_file_backed_for_execution(&path, runtime.storage_execution_owner()?)?;
    reopened.with_recovered_region_snapshot(&mut |recovered, _| {
        let actual = recovered
            .selected_control()
            .context("cold open lost checkpoint A")?;
        assert_eq!(actual.id(), checkpoint);
        assert_eq!(
            actual
                .copies()
                .map(|w| *w.certificate())
                .collect::<Vec<_>>(),
            certificates
        );
        assert_eq!(
            recovered
                .gc_manifest
                .context("cold open lost uncovered B progress")?
                .epoch,
            stalled_epoch
        );
        assert_eq!(recovered.root_object_ids, vec![1, 2]);
        let winners = recovered.materialize_reachable_objects_with_roots(&[])?;
        assert_eq!(
            winners
                .iter()
                .map(|w| (w.object_id, w.version))
                .collect::<Vec<_>>(),
            vec![(1, 1), (2, 1)]
        );
        Ok(())
    })?;
    let mut cold_objects = install(&mut reopened, &runtime)?;
    for id in [1, 2] {
        assert_eq!(
            cold_objects.payload(ObjectId { object_index: id })?,
            ObjectPayload::Struct(vec![ObjectValue::I32(70 + id as i32)])
        );
    }
    Ok(())
}
