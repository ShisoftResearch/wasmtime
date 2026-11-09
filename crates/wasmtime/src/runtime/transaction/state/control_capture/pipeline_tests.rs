//! Real-file full capture and cold root tracing, using the parent test module's
//! actual owned-file publication fixtures.
use super::*;

#[test]
fn real_full_capture_installs_then_cold_scan_keeps_only_durable_roots() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("complete-capture");
    {
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store();
        let mut log = TxDurableLog::create_file_backed_for_execution(
            &path,
            128,
            None,
            runtime.storage_execution_owner()?,
        )?;
        seed(&mut log)?;
        let mut objects = install(&mut log, &runtime)?;
        runtime.set_durable_gc_pending(true)?;
        let permit = runtime.begin_durable_gc_for_test()?;
        let mut prepared = PreparedControlCapture::begin(&mut log, &runtime, &permit, 1)?;
        for step in 0..1000 {
            if prepared.step(&mut log, &runtime, &mut objects, 64)?.ready {
                break;
            }
            assert!(step < 999);
        }
        let mut finalizing =
            FinalControlCapture::from_prepared(&mut prepared, &permit, &log.gc_page_reader()?)?;
        let mut ready = false;
        let mut encoded = 0;
        let error = finalizing
            .step(
                &mut log,
                &runtime,
                &permit,
                &TransactionConfig::default(),
                0,
                2,
            )
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("allocation floor omits copied object")
        );
        assert!(
            crate::runtime::vm::block_region::ValidatedControlBundle::read_selected(
                &log.gc_page_reader()?,
                0
            )?
            .is_none(),
            "invalid input must not publish a bad newest head"
        );
        for _ in 0..1000 {
            let progress = finalizing.step(
                &mut log,
                &runtime,
                &permit,
                &TransactionConfig::default(),
                runtime.persistent_object_allocation_frontier()?,
                2,
            )?;
            encoded += progress.encoded_records;
            if progress.install_ready {
                ready = true;
                break;
            }
        }
        assert!(ready);
        // This small full capture packs into one carrier LP plus its seal.
        // Physical record counts must not stand in for captured proof facts.
        assert_eq!(encoded, 2);
        assert!(runtime.set_durable_gc_pending(false).is_err());
        let selected = finalizing.verified.as_ref().unwrap().selected();
        assert_eq!(selected.copies().count(), 2);
        assert_eq!(selected.roots().count(), 1);
        use crate::runtime::transaction::persist::gc_control::ControlClass;
        let envelope = selected.envelope();
        assert!(envelope.total > encoded);
        assert_eq!(envelope.counts[ControlClass::Copy as usize], 2);
        assert_eq!(envelope.counts[ControlClass::Global as usize], 1);
        assert_eq!(envelope.counts[ControlClass::Floors as usize], 1);
        assert_eq!(envelope.counts[ControlClass::CaptureContract as usize], 1);
        let expected_batch = selected.id();
        let mut local_installed = false;
        log.install_control_publication(&runtime, &mut finalizing.verified, || {
            local_installed = true;
        })?;
        assert!(local_installed);
        assert!(finalizing.verified.is_none());
        let mut retirement = log.prepare_control_retirement(&runtime, &permit)?;
        {
            use crate::runtime::vm::block_region::io_measurement;
            // Both runtimes hold real GC admission simultaneously. Runtime B
            // has no storage claim and must not lend its independent source
            // registry to A's already-authorized physical retirement cursor.
            let foreign = TransactionRegionRuntime::default();
            let _attachment = foreign.attach_store();
            foreign.set_durable_gc_pending(true)?;
            let foreign_permit = foreign.begin_durable_gc_for_test()?;
            let _measurement = io_measurement::begin();
            let error = log
                .retire_control_history_step(&mut retirement, &foreign, &foreign_permit, 1)
                .unwrap_err();
            assert!(format!("{error:#}").contains("another runtime"));
            let measured = io_measurement::snapshot();
            assert_eq!(measured.write_attempted_calls, 0);
            assert_eq!(measured.flush_attempted_calls, 0);
            assert_eq!(measured.fence_data_attempted_calls, 0);
            assert_eq!(measured.fence_all_attempted_calls, 0);
        }
        let key = log.gc_page_reader()?.with_region_view(0, |view| {
            view.mapped_region_source()
                .context("retirement fixture has no backing")?
                .storage_coordination_key()
        })?;
        let mut permit = Some(permit);
        // Two real I/O failures on the same retained retirement attempt. The
        // second call must finish that exact span before a semantic rescan.
        use crate::runtime::vm::block_region::{
            MappingIoFaultKind, MappingIoFaultTiming, inject_mapping_io_fault,
        };
        for kind in [MappingIoFaultKind::Flush, MappingIoFaultKind::FenceData] {
            let admitted = permit.take().unwrap();
            {
                let _fault =
                    inject_mapping_io_fault(key.clone(), kind, 1, MappingIoFaultTiming::After);
                let error = log
                    .retire_control_history_step(&mut retirement, &runtime, &admitted, 1)
                    .unwrap_err();
                assert!(format!("{error:#}").contains("injected actual mapping"));
            }
            drop(admitted);
            assert!(runtime.begin_user_transaction_region().is_err());
            permit = Some(runtime.begin_durable_gc_for_test()?);
        }
        let mut retired_logs = 0;
        let mut retired_data = 0;
        let mut retired_bytes = 0;
        let mut done = false;
        for _ in 0..1000 {
            let admitted = permit.take().unwrap();
            let progress =
                log.retire_control_history_step(&mut retirement, &runtime, &admitted, 1)?;
            assert!(progress.work <= 1);
            assert!(!progress.blocked);
            retired_logs += progress.retired_log_blocks.len();
            retired_data += progress.retired_data_chunks.len();
            retired_bytes += progress.retired_bytes;
            drop(admitted);
            // This denial is between actual GC permits, and therefore proves
            // retained pending/session exclusion rather than only gc_active.
            assert!(runtime.begin_user_transaction_region().is_err());
            if progress.done {
                done = true;
                break;
            }
            permit = Some(runtime.begin_durable_gc_for_test()?);
        }
        assert!(done);
        assert!(retired_logs > 0);
        assert!(retired_data > 0 && retired_bytes > 0);
        assert!(runtime.set_durable_gc_pending(false).is_err());
        drop(retirement);
        runtime.set_durable_gc_pending(false)?;
        assert!(runtime.begin_user_transaction_region().is_ok());
        let selected = crate::runtime::vm::block_region::ValidatedControlBundle::read_selected(
            &log.gc_page_reader()?,
            0,
        )?
        .unwrap();
        assert_eq!(selected.id(), expected_batch);
        // Same-process host holdings survive online policy installation.
        assert_eq!(
            objects.payload(ObjectId { object_index: 2 })?,
            ObjectPayload::Struct(vec![ObjectValue::I32(72)])
        );
    }
    // Every original execution owner/mapping and host handle is now gone.
    // Restart root tracing must not make a detached carrier into a durable root.
    let runtime = TransactionRegionRuntime::default();
    let mut reopened =
        TxDurableLog::open_file_backed_for_execution(&path, runtime.storage_execution_owner()?)?;
    reopened.with_recovered_region_snapshot(&mut |recovered, _| {
        let selected = recovered
            .selected_control()
            .context("missing grouped control after reopen")?;
        assert_eq!(selected.copies().count(), 2);
        assert_eq!(selected.roots().count(), 1);
        assert_eq!(recovered.root_object_ids, vec![1]);
        let winners = recovered.materialize_reachable_objects_with_roots(&[])?;
        assert_eq!(winners.len(), 1);
        assert_eq!(winners[0].object_id, 1);
        Ok(())
    })?;
    Ok(())
}
