//! Real-file full capture and cold root tracing, using the parent test module's
//! actual owned-file publication fixtures.
use super::*;
use crate::runtime::transaction::durable_gc::ReadBudget;

#[test]
fn final_capture_rejects_invalidated_observation_between_real_read_stages_without_effects()
-> Result<()> {
    use crate::runtime::vm::block_region::{
        FileBackedMemoryBlockRegion, io_measurement, rewrite_same_bytes_for_capture_for_test,
    };
    for after_reconcile in [false, true] {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("cross-stage-observation");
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
        let mut alias = FileBackedMemoryBlockRegion::open_with_execution_owner(
            &path,
            Some(runtime.storage_execution_owner()?),
        )?;
        runtime.set_durable_gc_pending(true)?;
        let permit = runtime.begin_durable_gc_for_test()?;
        let mut prepared = PreparedControlCapture::begin(&mut log, &runtime, &permit, 1)?;
        let mut ready = false;
        for _ in 0..1000 {
            if prepared.step(&mut log, &runtime, &mut objects, 64)?.ready {
                ready = true;
                break;
            }
        }
        assert!(ready);
        let mut finalizing =
            FinalControlCapture::from_prepared(&mut prepared, &permit, &log.gc_page_reader()?)?;
        let budget = ReadBudget { bytes: 7, work: 3 };
        let mut paused = false;
        for _ in 0..100_000 {
            let progress = finalizing.step_budgeted(
                &mut log,
                &runtime,
                &permit,
                &TransactionConfig::default(),
                runtime.persistent_object_allocation_frontier()?,
                2,
                budget,
            )?;
            assert!(progress.read_bytes <= budget.bytes && progress.work <= budget.work);
            assert_eq!(progress.encoded_records, 0);
            assert!(!progress.install_ready);
            if after_reconcile {
                paused = finalizing.reconciled_for_test();
            } else if progress.read_bytes > 0 {
                // Preparation-owner disposal also consumes work. Wait for an
                // actual read under the final observation before invalidating it.
                assert!(!finalizing.reconciled_for_test());
                paused = true;
            }
            if paused {
                break;
            }
        }
        assert!(paused, "did not reach requested observation boundary");
        let image = std::fs::read(&path)?;
        // The actual native write path permanently ends read reuse even
        // though every file byte, scope and storage incarnation stays equal.
        rewrite_same_bytes_for_capture_for_test(
            &mut alias,
            finalizing.capture_barrier_for_test()?,
        )?;
        assert_eq!(std::fs::read(&path)?, image);
        let measurement = io_measurement::begin();
        let error = finalizing
            .step_budgeted(
                &mut log,
                &runtime,
                &permit,
                &TransactionConfig::default(),
                runtime.persistent_object_allocation_frontier()?,
                2,
                budget,
            )
            .unwrap_err();
        let io = io_measurement::snapshot();
        drop(measurement);
        assert!(
            format!("{error:#}").contains(
                "capture read observation invalidated by preparation or control registration"
            ),
            "{error:#}"
        );
        assert_eq!(io.write_attempted_calls, 0);
        assert_eq!(io.flush_attempted_calls, 0);
        assert_eq!(
            io.fence_data_attempted_calls + io.fence_all_attempted_calls,
            0
        );
        assert_eq!(std::fs::read(&path)?, image);
        assert!(finalizing.verified.is_none());
        assert!(
            crate::runtime::vm::block_region::ValidatedControlBundle::read_selected(
                &log.gc_page_reader()?,
                0,
            )?
            .is_none()
        );
        assert!(runtime.begin_user_transaction_region().is_err());
        assert!(log.prepare_publication_target(&runtime).is_err());
    }
    Ok(())
}

/// Inspect the physical LP payloads as well as the flattened recovery view:
/// two certificates in RAM alone would not prove grouped publication.
fn physical_copy_groups(log: &TxDurableLog, region: u32) -> Result<Vec<Vec<GcCopyCertificate>>> {
    use crate::runtime::transaction::persist::{GC_RELOCATION_STREAM, RecoveredGcRecord};
    use crate::runtime::vm::TxDataRecordHeader;
    use crate::runtime::vm::block_region::{capture_copy_certificates, discover_streams};
    let entries =
        log.log_entries_for_region_for_test(usize::try_from(region)?, GC_RELOCATION_STREAM);
    log.gc_page_reader()?.with_region_view(region, |view| {
        let mut groups = Vec::new();
        for entry in entries {
            let at = entry.data_block as usize * view.block_size() + entry.data_offset as usize;
            let header = TxDataRecordHeader::from_bytes(view.read(at, 24)?)?;
            let record = RecoveredGcRecord::decode_record(
                &view.read(at, 24 + header.payload_len as usize)?,
                GC_RELOCATION_STREAM,
                entry,
            )?;
            let group = GcCopyCertificate::decode_group(&record.payload)?;
            assert_eq!(
                (record.epoch, record.sequence),
                (group[0].epoch, group[0].serial)
            );
            groups.push(group);
        }
        assert_eq!(
            capture_copy_certificates(view, region, &discover_streams(view)?)?,
            groups.iter().flatten().copied().collect::<Vec<_>>()
        );
        Ok(groups)
    })
}

#[test]
fn control_copy_group_keeps_both_old_aliases_until_end_of_inventory_drain() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let runtime = TransactionRegionRuntime::default();
    let _attachment = runtime.attach_store();
    let mut log = TxDurableLog::create_file_backed_for_execution(
        &directory.path().join("group-end-drain"),
        128,
        None,
        runtime.storage_execution_owner()?,
    )?;
    seed(&mut log)?;
    let mut objects = install(&mut log, &runtime)?;
    let ids = [ObjectId { object_index: 1 }, ObjectId { object_index: 2 }];
    let before = ids.map(|id| {
        runtime
            .persistent_object_directory_entry(id)
            .unwrap()
            .unwrap()
    });
    let aliases = ids.map(|id| objects.transaction_ref_handle_for_object_id(id).unwrap());
    runtime.set_durable_gc_pending(true)?;
    let permit = runtime.begin_durable_gc_for_test()?;
    let mut prepared = PreparedControlCapture::begin(&mut log, &runtime, &permit, 1)?;
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        let bytes_before = std::fs::read(directory.path().join("group-end-drain"))?;
        let mut ready = false;
        for _ in 0..1000 {
            let progress = prepared.step(&mut log, &runtime, &mut objects, 64)?;
            assert!(progress.bytes <= 64);
            assert_eq!(progress.copied_objects, 0);
            assert_eq!(progress.copied_bytes, 0);
            assert!(physical_copy_groups(&log, 0)?.is_empty());
            for (index, id) in ids.into_iter().enumerate() {
                assert!(same_source(
                    &before[index],
                    &runtime.persistent_object_directory_entry(id)?.unwrap()
                ));
                assert_eq!(
                    objects.object_id_for_transaction_ref_handle(aliases[index])?,
                    id
                );
                assert_eq!(
                    objects.payload(id)?,
                    ObjectPayload::Struct(vec![ObjectValue::I32(71 + index as i32)])
                );
            }
            if progress.ready {
                ready = true;
                break;
            }
        }
        assert!(ready);
        let (barrier, certificates) = prepared.into_captured_objects(&permit)?;
        assert_eq!(
            certificates
                .iter()
                .map(|c| c.expected.object)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert!(certificates[0].serial < certificates[1].serial);
        for certificate in &certificates {
            assert_eq!(certificate.origin.initial, certificate.expected);
            assert_eq!(certificate.expected, certificate.replacement);
            assert_eq!(certificate.predecessor_serial, 0);
        }
        assert_eq!(
            std::fs::read(directory.path().join("group-end-drain"))?,
            bytes_before
        );
        barrier.validate_reader(&log.gc_page_reader()?)?;
        return Ok(());
    }
    let mut staged = 0;
    let mut drained = false;
    let mut ready = false;
    for _ in 0..1000 {
        let staging = matches!(&prepared.phase, CopyPhase::Publish { .. });
        let progress = prepared.step(&mut log, &runtime, &mut objects, 64)?;
        assert!(progress.bytes <= 64);
        if staging {
            staged += 1;
        }
        if progress.copied_objects != 0 {
            assert!(!drained);
            assert_eq!(staged, 2);
            assert_eq!(progress.copied_objects, 2);
            assert_eq!(
                physical_copy_groups(&log, 0)?
                    .iter()
                    .map(Vec::len)
                    .collect::<Vec<_>>(),
                vec![2]
            );
            drained = true;
        }
        for (index, id) in ids.into_iter().enumerate() {
            let current = runtime.persistent_object_directory_entry(id)?.unwrap();
            assert_eq!(same_source(&before[index], &current), !drained);
            assert_eq!(current.record_version, before[index].record_version);
            assert_eq!(current.directory_version, before[index].directory_version);
            assert_eq!(
                objects.object_id_for_transaction_ref_handle(aliases[index])?,
                id
            );
            assert_eq!(
                objects.payload(id)?,
                ObjectPayload::Struct(vec![ObjectValue::I32(71 + index as i32)])
            );
        }
        if !drained {
            assert!(physical_copy_groups(&log, 0)?.is_empty());
            assert!(prepared.certificates.is_empty());
        }
        if progress.ready {
            ready = true;
            break;
        }
    }
    assert!(ready && drained);
    let (barrier, certificates) = prepared.into_captured_objects(&permit)?;
    assert_eq!(certificates, physical_copy_groups(&log, 0)?.remove(0));
    assert_eq!(
        certificates
            .iter()
            .map(|c| c.replacement.object)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert!(certificates[0].serial < certificates[1].serial);
    barrier.validate_reader(&log.gc_page_reader()?)?;
    Ok(())
}

#[test]
fn control_reuse_and_region_change_drain_copies_in_certificate_inventory_id_order() -> Result<()> {
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        return offset_cohort_refusal_and_local_capture();
    }

    let directory = tempfile::tempdir()?;
    let runtime = TransactionRegionRuntime::default();
    let _attachment = runtime.attach_store();
    let paths = [directory.path().join("zero"), directory.path().join("one")];
    let mut log = TxDurableLog::create_file_backed(&paths[0], 128)?;
    seed(&mut log)?;
    for id in [3, 4] {
        let bytes = encode_object_record_for_test(
            id,
            1,
            101,
            &ObjectPayload::Struct(vec![ObjectValue::I32(70 + id as i32)]),
        )?;
        publish(
            &mut log,
            PendingPublication::persistent_object(PackedGranuleDomain::TStruct, id, 1, 101, bytes)?,
            id as u32 + 10,
        )?;
    }
    for (global, id) in [(1, 3), (2, 4)] {
        publish(
            &mut log,
            PendingPublication::persistent_global_root(global, 1, [Some(id)])?,
            20 + global as u32,
        )?;
    }
    drop(log);
    let mut other = TxDurableLog::create_file_backed(&paths[1], 128)?;
    other.ensure_type_layout(&PersistentTypeLayout::Struct {
        id: TypeLayoutId::new(101).unwrap(),
        fingerprint: 101,
        body_size: 20,
        fields: vec![StructTraceField {
            field_index: 0,
            field_offset: 0,
            value_size: 20,
            kind: TraceSlotKind::Scalar,
        }],
    })?;
    for id in [5, 6] {
        let bytes = encode_object_record_for_test(
            id,
            1,
            101,
            &ObjectPayload::Struct(vec![ObjectValue::I32(70 + id as i32)]),
        )?;
        publish(
            &mut other,
            PendingPublication::persistent_object(PackedGranuleDomain::TStruct, id, 1, 101, bytes)?,
            id as u32,
        )?;
    }
    for (global, id) in [(3, 5), (4, 6)] {
        publish(
            &mut other,
            PendingPublication::persistent_global_root(global, 1, [Some(id)])?,
            7 + global as u32,
        )?;
    }
    drop(other);
    let regions = paths
        .iter()
        .map(|path| {
            crate::runtime::vm::block_region::FileBackedMemoryBlockRegion::open_for_test(path)
        })
        .collect::<Result<Vec<_>>>()?;
    let mut log = TxDurableLog::with_backend(crate::runtime::transaction::persist_region_set::MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(regions)?);
    let mut objects = ObjectTable::default();
    log.with_recovered_region_snapshot(&mut |recovered, mapped| {
        let winners = recovered.materialize_reachable_objects_with_roots(&[2])?;
        assert_eq!(winners.len(), 6);
        let mapped = mapped.context("missing reuse fixture mapping")?;
        runtime.install_recovered_type_layouts(&recovered.type_layouts)?;
        runtime.install_recovered_persistent_object_directory_entries(&winners, mapped.clone())?;
        objects.rebuild_from_mapped_recovered_object_winners(
            &recovered.type_layouts,
            &winners,
            mapped,
        )?;
        Ok(())
    })?;
    objects.set_shared_region_runtime(Some(runtime.clone()));
    runtime.set_durable_gc_pending(true)?;
    let permit = runtime.begin_durable_gc_for_test()?;
    let reused = prior_copy(&mut log, &runtime, &mut objects, &permit)?;
    let mut prepared = PreparedControlCapture::begin(&mut log, &runtime, &permit, 2)?;
    let mut drains = Vec::new();
    let mut reuse_count = 0;
    let mut scope_drained = false;
    let mut ready = false;
    for _ in 0..1000 {
        let scope_boundary = matches!(&prepared.phase, CopyPhase::Publish { certificate, .. } if certificate.expected.region == 1)
            && prepared.certificates.len() == 2;
        let progress = prepared.step(&mut log, &runtime, &mut objects, 64)?;
        if progress.copied_objects != 0 {
            drains.push(progress.copied_objects);
        }
        if scope_boundary {
            assert_eq!(progress.copied_objects, 2);
            assert_eq!(
                prepared
                    .certificates
                    .iter()
                    .map(|c| c.replacement.object)
                    .collect::<Vec<_>>(),
                vec![1, 2, 3, 4]
            );
            assert!(
                physical_copy_groups(&log, 1)?.is_empty(),
                "new scope must wait for the old group to drain"
            );
            scope_drained = true;
        }
        if progress.reused_certificates != 0 {
            assert_eq!(
                drains,
                vec![1],
                "lower-ID pending copy must drain before reuse"
            );
            assert_eq!(prepared.certificates.len(), 2);
            assert_eq!(prepared.certificates[1], reused);
            reuse_count += progress.reused_certificates;
        }
        if progress.ready {
            ready = true;
            break;
        }
    }
    assert!(ready);
    assert_eq!(reuse_count, 1);
    assert_eq!(drains, vec![1, 2, 2]);
    assert!(scope_drained);
    let (_barrier, certificates) = prepared.into_captured_objects(&permit)?;
    assert_eq!(
        certificates
            .iter()
            .map(|c| c.replacement.object)
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5, 6]
    );
    assert_eq!(certificates[1], reused);
    let groups = physical_copy_groups(&log, 0)?;
    assert_eq!(
        groups.iter().map(Vec::len).collect::<Vec<_>>(),
        vec![1, 1, 2]
    );
    assert_eq!(groups[1], certificates[..1]);
    assert_eq!(groups[2], certificates[2..4]);
    assert_eq!(
        physical_copy_groups(&log, 1)?,
        vec![certificates[4..].to_vec()]
    );
    assert!(groups[2][0].serial < groups[2][1].serial);
    Ok(())
}

#[test]
fn real_full_capture_installs_then_cold_scan_keeps_only_durable_roots() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("complete-capture");
    #[cfg(feature = "transaction-gc-offset-moving")]
    let expected_physical_roots;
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
        #[cfg(feature = "transaction-gc-offset-moving")]
        {
            // Derive the exact INPUT slot before capture, from the installed,
            // validated ordinary source. Do not infer its address from output.
            let entry = runtime
                .persistent_object_directory_entry(ObjectId { object_index: 1 })?
                .context("fixture durable root source missing")?;
            let address = log.describe_gc_resident_object_extent(&entry)?.address();
            let offset = u64::from(address.block)
                * crate::runtime::vm::block_region::BLOCK_SIZE as u64
                + u64::from(address.offset);
            let raw = crate::runtime::transaction::direct_address::PersistentDirectRef::new(
                offset,
                address.generation,
            )?
            .as_raw();
            let mut slot = [0u8; 16];
            slot[..8].copy_from_slice(&raw.to_le_bytes());
            slot[8..].copy_from_slice(&2u64.to_le_bytes()); // object 1 + 1
            expected_physical_roots = vec![persist::direct_move::DirectMoveRoot {
                key: PersistentRootKey::Global {
                    instance: None,
                    global_index: 0,
                },
                version: 1,
                slots: vec![slot],
            }];
        }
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
        // The observation has as many slices as the actual records require.
        // An invalid floor must fail before encoding/reservation, independent
        // of how many bounded read-only stages precede publication planning.
        let before_invalid_floor = std::fs::read(&path)?;
        let measurement = crate::runtime::vm::block_region::io_measurement::begin();
        let mut refused = None;
        let budget = ReadBudget { bytes: 7, work: 3 };
        for _ in 0..100_000 {
            match finalizing.step_budgeted(
                &mut log,
                &runtime,
                &permit,
                &TransactionConfig::default(),
                0,
                2,
                budget,
            ) {
                Ok(progress) => {
                    assert!(progress.read_bytes <= budget.bytes && progress.work <= budget.work);
                    assert_eq!(progress.encoded_records, 0);
                    assert!(!progress.install_ready);
                }
                Err(error) => {
                    refused = Some(error);
                    break;
                }
            }
        }
        let io = crate::runtime::vm::block_region::io_measurement::snapshot();
        drop(measurement);
        assert_eq!(io.write_attempted_calls, 0);
        assert_eq!(io.flush_attempted_calls, 0);
        assert_eq!(
            io.fence_data_attempted_calls + io.fence_all_attempted_calls,
            0
        );
        assert_eq!(std::fs::read(&path)?, before_invalid_floor);
        let error = refused.context("invalid floor was not rejected after bounded observation")?;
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
        #[cfg(feature = "transaction-gc-offset-moving")]
        assert_eq!(
            selected.physical_roots(),
            expected_physical_roots.as_slice()
        );
        use crate::runtime::transaction::persist::gc_control::ControlClass;
        let envelope = selected.envelope();
        assert!(envelope.total > encoded);
        assert_eq!(envelope.counts[ControlClass::Copy.wire() as usize], 2);
        #[cfg(not(feature = "transaction-gc-offset-moving"))]
        assert_eq!(envelope.counts[ControlClass::Global.wire() as usize], 1);
        #[cfg(feature = "transaction-gc-offset-moving")]
        {
            use crate::runtime::transaction::persist::gc_control::moving::MovingClass;
            assert_eq!(envelope.counts[ControlClass::Global.wire() as usize], 0);
            let physical_root = ControlClass::Moving(MovingClass::PhysicalRoot);
            assert_eq!(envelope.counts[physical_root.wire() as usize], 1);
        }
        assert_eq!(envelope.counts[ControlClass::Floors.wire() as usize], 1);
        assert_eq!(envelope.counts[ControlClass::CaptureContract.wire() as usize], 1);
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
                assert!(format!("{error:#}").contains("injected actual mapping"), "{error:#}");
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
        if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            // Both originals share the ordinary data chunk with the root.
            // GCIP1 must retain that chunk; only its superseded logs retire.
            assert_eq!(retired_data, 0);
            for certificate in
                crate::runtime::vm::block_region::ValidatedControlBundle::read_selected(
                    &log.gc_page_reader()?,
                    0,
                )?
                .unwrap()
                .copies()
                .map(|w| *w.certificate())
            {
                let mut validation =
                    GcObjectValidation::from_reference(certificate.expected, false)?;
                while !log.validate_gc_object_step(&mut validation, 128, 1)?.done {}
                assert_eq!(validation.finish()?.reference(), certificate.expected);
            }
        } else {
            assert!(retired_data > 0);
        }
        assert!(retired_bytes > 0);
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
        #[cfg(feature = "transaction-gc-offset-moving")]
        assert_eq!(
            selected.physical_roots(),
            expected_physical_roots.as_slice()
        );
        assert_eq!(recovered.root_object_ids, vec![1]);
        let winners = recovered.materialize_reachable_objects_with_roots(&[])?;
        assert_eq!(winners.len(), 1);
        assert_eq!(winners[0].object_id, 1);
        Ok(())
    })?;
    Ok(())
}
