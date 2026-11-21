use super::*;
use crate::runtime::transaction::object_heap::encode_object_record_for_test;
use crate::runtime::transaction::persist::{PendingPublication, StreamPublisher};
use crate::runtime::transaction::type_layout::{
    PersistentTypeLayout, StructTraceField, TraceSlotKind, TypeLayoutId,
};
use crate::runtime::transaction::{ObjectPayload, ObjectValue};
use crate::runtime::vm::PackedGranuleDomain;

#[path = "pipeline_tests.rs"]
mod pipeline;

#[path = "initialization_tests.rs"]
mod initialization;

#[path = "reuse_tests.rs"]
mod reuse;

#[path = "forget_tests.rs"]
mod forget;

#[path = "forget_source_guard_tests.rs"]
mod forget_source_guard;

#[path = "space_tests.rs"]
// This scenario stops between increments of control preparation to exhaust
// storage. The synchronous reference collector has no such public boundary.
#[cfg(any(
    feature = "transaction-gc-retained",
    feature = "transaction-gc-parallel"
))]
mod space;

#[path = "resident_extent_tests.rs"]
mod resident_extent;

#[path = "maintenance_first_use_tests.rs"]
mod maintenance_first_use;

#[path = "retention_tests.rs"]
mod retention;

fn publish(log: &mut TxDurableLog, publication: PendingPublication, txid: u32) -> Result<()> {
    persist::test_support::publish_raw_publications_for_test(log, 7, txid, &[publication])?;
    Ok(())
}

fn seed(log: &mut TxDurableLog) -> Result<()> {
    log.ensure_type_layout(&PersistentTypeLayout::Struct {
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
    for id in [1, 2] {
        let bytes = encode_object_record_for_test(
            id,
            1,
            101,
            &ObjectPayload::Struct(vec![ObjectValue::I32(70 + id as i32)]),
        )?;
        publish(
            log,
            PendingPublication::persistent_object(PackedGranuleDomain::TStruct, id, 1, 101, bytes)?,
            id as u32,
        )?;
    }
    // Deliberately share the current writable object-data chunk with a root:
    // the ordinary mixed cleaner must not be the capture inventory oracle.
    publish(
        log,
        PendingPublication::persistent_global_root(0, 1, [Some(1)])?,
        3,
    )
}

fn install(log: &mut TxDurableLog, runtime: &TransactionRegionRuntime) -> Result<ObjectTable> {
    #[cfg(feature = "transaction-address-offset")]
    {
        let permit = runtime.begin_storage_recovery()?;
        refresh_direct_chain(log, runtime, &permit)?;
    }
    let mut objects = ObjectTable::default();
    log.with_recovered_region_snapshot(&mut |recovered, mapped| {
        // ID 2 is a detached host/bridge survivor, not a durable root. The GC
        // capture's completed mark must preserve it through this preparation.
        let winners = recovered.materialize_reachable_objects_with_roots(&[2])?;
        ensure!(winners.len() == 2, "fixture did not retain host survivor");
        let source = mapped.context("fixture mapping absent")?;
        runtime.install_recovered_type_layouts(&recovered.type_layouts)?;
        let (frontier, versions) = recovered.committed_object_floors()?;
        runtime.observe_persistent_object_allocation_frontier(frontier)?;
        runtime.observe_recovered_object_versions(
            versions
                .into_iter()
                .map(|(id, version)| (ObjectId { object_index: id }, version)),
        )?;
        runtime.install_recovered_persistent_object_directory_entries(&winners, source.clone())?;
        objects.rebuild_from_mapped_recovered_object_winners(
            &recovered.type_layouts,
            &winners,
            source,
        )?;
        Ok(())
    })?;
    objects.set_shared_region_runtime(Some(runtime.clone()));
    Ok(objects)
}

/// These fixtures publish through raw native test sinks instead of the guest
/// commit path. Mirror its missing registry/cell installation from a complete
/// authenticated recovery plan at a quiescent boundary, never from object IDs.
#[cfg(feature = "transaction-address-offset")]
fn refresh_direct_chain(
    log: &TxDurableLog,
    runtime: &TransactionRegionRuntime,
    permit: &region_runtime::PersistentGcRegionPermit,
) -> Result<()> {
    use crate::runtime::transaction::direct_chain::{DirectChain, DirectChainMember};
    runtime.validate_capture_admission(permit)?;
    let reader = log.gc_page_reader()?;
    log.with_recovered_region_snapshot(&mut |recovered, mapped| {
        let plan = persist::direct_chain_recovery::plan(recovered, &reader)?;
        let mut members: BTreeMap<_, _> = plan
            .versions
            .iter()
            .map(|v| {
                (
                    v.raw,
                    DirectChainMember {
                        object: ObjectId {
                            object_index: v.object,
                        },
                        raw: v.raw,
                        predecessor: v.metadata.predecessor,
                        current_chain: v.current_chain,
                    },
                )
            })
            .collect();
        let publications = plan
            .publications
            .into_iter()
            .map(|p| {
                let physical = p
                    .members
                    .into_iter()
                    .map(|raw| {
                        members
                            .remove(&raw)
                            .context("fixture publication lacks its authenticated physical member")
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok((p.key, p.outcome, physical))
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(members.is_empty(), "fixture has unowned physical members");
        let prepared = DirectChain::prepare_recovered_state(plan.timestamp_floor, publications)?;
        let source = mapped.context("fixture mapping absent")?;
        let owner = runtime.storage_execution_owner()?;
        for write in plan.forward_writes {
            source.store_rebuildable_forward_cell_with_owner(
                usize::try_from(write.cell_offset)?,
                write.successor,
                &owner,
            )?;
        }
        let displaced = runtime
            .direct_chain()
            .lock_recovered_install()?
            .install_recovered(prepared);
        drop(displaced);
        Ok(())
    })?;
    Ok(())
}

/// Direct references cannot encode a cohort region. Exercise the actual bound
/// publication rejection before native mutation, then a real local sealed
/// capture and cold reopen rather than suppressing multi-region test coverage.
fn offset_cohort_refusal_and_local_capture() -> Result<()> {
    use crate::runtime::transaction::persist_region_set::MultiRegionDurableLogBackend;
    use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, io_measurement};
    let directory = tempfile::tempdir()?;
    let paths = [directory.path().join("zero"), directory.path().join("one")];
    for path in &paths {
        drop(FileBackedMemoryBlockRegion::create_for_test(path, 32)?);
    }
    let regions = paths
        .iter()
        .map(|path| FileBackedMemoryBlockRegion::open_for_test(path))
        .collect::<Result<Vec<_>>>()?;
    let mut cohort = TxDurableLog::with_backend(
        MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(regions)?,
    );
    let runtime = TransactionRegionRuntime::default();
    let _attachment = runtime.attach_store();
    let target = cohort.prepare_publication_target(&runtime)?;
    let lease = runtime.acquire_log_segment()?;
    let (lease, binding) = target.bind(&runtime, lease, 1)?;
    let draft = PendingPublication::persistent_object(
        PackedGranuleDomain::TStruct,
        1,
        1,
        101,
        encode_object_record_for_test(
            1,
            1,
            101,
            &ObjectPayload::Struct(vec![ObjectValue::I32(71)]),
        )?,
    )?;
    let before = paths
        .iter()
        .map(std::fs::read)
        .collect::<std::io::Result<Vec<_>>>()?;
    {
        let _measurement = io_measurement::begin();
        let mut sink = cohort.bound_stream_sink(&binding)?;
        let publisher = StreamPublisher::new(&mut sink, lease.stream_id(), 1);
        #[cfg(feature = "transaction-address-offset")]
        let publisher = publisher.with_direct_chain(persist::DirectPublicationPlan {
            timestamp: 1,
            ..Default::default()
        });
        let mut publisher = publisher;
        let error = publisher
            .publish_object_publications_before_commit_with_markers(&[
                draft,
                PendingPublication::persistent_global_root(0, 1, [Some(1)])?,
            ])
            .unwrap_err();
        assert!(format!("{error:#}").contains("single native region"));
        let measured = io_measurement::snapshot();
        assert_eq!(measured.write_attempted_calls, 0);
        assert_eq!(measured.flush_attempted_calls, 0);
        assert_eq!(measured.fence_data_attempted_calls, 0);
        assert_eq!(measured.fence_all_attempted_calls, 0);
    }
    assert_eq!(
        paths
            .iter()
            .map(std::fs::read)
            .collect::<std::io::Result<Vec<_>>>()?,
        before
    );
    drop(binding);
    runtime.release_log_segment_reusable(lease)?;
    drop(cohort);
    let path = directory.path().join("local");
    let local_runtime = TransactionRegionRuntime::default();
    let _local_attachment = local_runtime.attach_store();
    let mut log = TxDurableLog::create_file_backed_for_execution(
        &path,
        128,
        None,
        local_runtime.storage_execution_owner()?,
    )?;
    seed(&mut log)?;
    let mut objects = install(&mut log, &local_runtime)?;
    local_runtime.set_durable_gc_pending(true)?;
    let permit = local_runtime.begin_durable_gc_for_test()?;
    let certificate = prior_copy(&mut log, &local_runtime, &mut objects, &permit)?;
    assert_eq!(certificate.origin.initial, certificate.expected);
    assert_eq!(certificate.expected, certificate.replacement);
    assert_eq!(certificate.predecessor_serial, 0);
    for id in [1, 2] {
        assert_eq!(
            objects.payload(ObjectId { object_index: id })?,
            ObjectPayload::Struct(vec![ObjectValue::I32(70 + id as i32)])
        );
    }
    drop(permit);
    local_runtime.set_durable_gc_pending(false)?;
    drop(objects);
    drop(log);
    drop(_local_attachment);
    drop(local_runtime);
    let mut cold = TxDurableLog::open_file_backed(&path)?;
    cold.with_recovered_region_snapshot(&mut |recovered, _| {
        assert_eq!(recovered.root_object_ids, vec![1]);
        let selected = recovered
            .selected_control()
            .context("local seal was not retained")?;
        assert_eq!(selected.copies().count(), 2);
        let live = recovered.materialize_reachable_objects_with_roots(&[])?;
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].object_id, 1);
        Ok(())
    })?;
    Ok(())
}

/// Create a genuine prior copy under ordinary quiescent admission, so the
/// exhaustive producer must handle a current GC_COPY source as well as a mixed
/// writable ordinary source. This fixture never fabricates a certificate.
fn prior_copy(
    log: &mut TxDurableLog,
    runtime: &TransactionRegionRuntime,
    objects: &mut ObjectTable,
    permit: &region_runtime::PersistentGcRegionPermit,
) -> Result<GcCopyCertificate> {
    #[cfg(feature = "transaction-address-offset")]
    {
        // GCIP1 has no standalone commit LP. Obtain the prior certificate from
        // an actual verified and installed complete main control seal.
        let mut prepared = PreparedControlCapture::begin(log, runtime, permit, 1)?;
        let mut ready = false;
        for _ in 0..1000 {
            if prepared.step(log, runtime, objects, 64)?.ready {
                ready = true;
                break;
            }
        }
        ensure!(ready, "initial in-place capture did not finish");
        let mut finalizing =
            FinalControlCapture::from_prepared(&mut prepared, permit, &log.gc_page_reader()?)?;
        ready = false;
        for _ in 0..1000 {
            if finalizing
                .step(
                    log,
                    runtime,
                    permit,
                    &TransactionConfig::default(),
                    runtime.persistent_object_allocation_frontier()?,
                    2,
                )?
                .install_ready
            {
                ready = true;
                break;
            }
        }
        ensure!(ready, "initial in-place seal did not finish");
        let certificate = *finalizing
            .verified
            .as_ref()
            .unwrap()
            .selected()
            .copies()
            .find(|w| w.certificate().expected.object == 2)
            .context("missing host in-place witness")?
            .certificate();
        log.install_control_publication(runtime, &mut finalizing.verified, || {})?;
        assert_eq!(certificate.origin.initial, certificate.expected);
        assert_eq!(certificate.expected, certificate.replacement);
        assert_eq!(certificate.predecessor_serial, 0);
        Ok(certificate)
    }
    #[cfg(not(feature = "transaction-address-offset"))]
    {
        let _ = permit;
        let expected = runtime
            .persistent_object_directory_entry(ObjectId { object_index: 2 })?
            .unwrap();
        let location = &expected.record_source.as_ref().unwrap().location;
        let extent = log.describe_gc_object_extent(PersistentRecoveredRecordLocation {
            object_id: expected.object_id,
            version: expected.record_version,
            data_block: location.data_block,
            data_offset: location.data_offset,
            record_len: location.record_len,
        })?;
        let mut validation = GcObjectValidation::from_extent(extent)?;
        while !log.validate_gc_object_step(&mut validation, 128, 1)?.done {}
        let source = validation.finish()?;
        let mut context = log.gc_page_reader()?.capture_copy_context()?;
        let provenance = context.prepare_source(source.reference(), source.kind())?;
        let mut copy = log.begin_gc_object_copy(source.clone())?;
        while !log.gc_copy_object_step(&mut copy, 128)? {}
        while !log.verify_gc_copy_step(&mut copy, 128, 1)?.done {}
        let (destination, replacement) = log.finish_gc_object_copy(&mut copy)?;
        let certificate = GcCopyCertificate {
            serial: 1,
            epoch: 1,
            predecessor_serial: provenance.predecessor_serial,
            kind: source.kind(),
            origin: provenance.origin,
            expected: source.reference(),
            replacement: destination.reference(),
        };
        log.publish_gc_copy_certificate(certificate, &source, &destination)?;
        let installed = runtime
            .apply_committed_persistent_relocation(&expected, replacement)?
            .unwrap();
        objects.install_persistent_object_directory_entry(installed)?;
        Ok(certificate)
    }
}

#[test]
fn exhaustive_capture_copies_ordinary_tail_and_reuses_host_prior_copy() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let runtime = TransactionRegionRuntime::default();
    let _attachment = runtime.attach_store();
    let mut log = TxDurableLog::create_file_backed_for_execution(
        &directory.path().join("exhaustive"),
        128,
        None,
        runtime.storage_execution_owner()?,
    )?;
    seed(&mut log)?;
    let mut objects = install(&mut log, &runtime)?;
    let aliases = [1, 2].map(|id| {
        objects
            .transaction_ref_handle_for_object_id(ObjectId { object_index: id })
            .unwrap()
    });
    runtime.set_durable_gc_pending(true)?;
    let permit = runtime.begin_durable_gc_for_test()?;
    let old_copy = prior_copy(&mut log, &runtime, &mut objects, &permit)?;
    let mut preparation = PreparedControlCapture::begin(&mut log, &runtime, &permit, 2)?;
    assert!(runtime.set_durable_gc_pending(false).is_err());
    let mut copied = 0;
    let mut bytes = 0;
    let mut reused = 0;
    for step in 0..1000 {
        let progress = preparation.step(&mut log, &runtime, &mut objects, 64)?;
        assert!(progress.bytes <= 64);
        copied += progress.copied_objects;
        bytes += progress.copied_bytes;
        reused += progress.reused_certificates;
        if progress.ready {
            break;
        }
        assert!(step < 999, "capture failed to finish");
    }
    assert_eq!(
        copied,
        if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            0
        } else {
            1
        }
    );
    assert_eq!(
        reused,
        if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            2
        } else {
            1
        }
    );
    let (barrier, certificates) = preparation.into_captured_objects(&permit)?;
    assert_eq!(certificates.len(), 2);
    assert_eq!(
        bytes,
        if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            0
        } else {
            u64::from(certificates[0].replacement.len)
        }
    );
    assert_eq!(
        certificates[1], old_copy,
        "reuse must preserve the whole committed certificate"
    );
    for (i, id) in [1, 2].into_iter().enumerate() {
        assert_eq!(
            objects.known_object_id_for_transaction_ref_handle(aliases[i]),
            Some(ObjectId { object_index: id })
        );
        assert_eq!(
            objects.payload(ObjectId { object_index: id })?,
            ObjectPayload::Struct(vec![ObjectValue::I32(70 + id as i32)])
        );
    }
    barrier.validate_reader(&log.gc_page_reader()?)?;
    drop(barrier);
    drop(preparation);
    runtime.set_durable_gc_pending(false)?;
    Ok(())
}

#[test]
fn selected_epoch_floor_survives_pgc_reset_and_never_wraps() {
    assert_eq!(fresh_gc_epoch(0, 91).unwrap(), 91);
    assert_eq!(fresh_gc_epoch(100, 91).unwrap(), 101);
    assert_eq!(fresh_gc_epoch(0, 0).unwrap(), 1);
    assert!(fresh_gc_epoch(u64::MAX, 0).is_err());
    assert!(fresh_gc_epoch(0, u64::MAX).is_err());
}

#[test]
fn small_control_capture_finishes_after_slice_budget_shrinks() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let runtime = TransactionRegionRuntime::default();
    let _attachment = runtime.attach_store();
    let mut log = TxDurableLog::create_file_backed_for_execution(
        &directory.path().join("small-budget"),
        128,
        None,
        runtime.storage_execution_owner()?,
    )?;
    seed(&mut log)?;
    let mut objects = install(&mut log, &runtime)?;
    runtime.set_durable_gc_pending(true)?;
    let permit = runtime.begin_durable_gc_for_test()?;
    let mut preparation = PreparedControlCapture::begin(&mut log, &runtime, &permit, 1)?;
    let mut shrunk = false;
    let mut complete = false;
    let mut copied = 0;
    for _ in 0..128 {
        #[cfg(not(feature = "transaction-address-offset"))]
        {
            shrunk |= matches!(preparation.phase, CopyPhase::SmallCopies);
        }
        #[cfg(feature = "transaction-address-offset")]
        {
            shrunk = true;
        }
        let budget = if shrunk { 56 } else { 4096 };
        let progress = preparation.step(&mut log, &runtime, &mut objects, budget)?;
        assert!(progress.bytes <= budget);
        copied += progress.copied_objects;
        if progress.ready {
            complete = true;
            break;
        }
    }
    assert!(shrunk && complete);
    assert_eq!(
        copied,
        if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            0
        } else {
            2
        }
    );
    let (barrier, certificates) = preparation.into_captured_objects(&permit)?;
    assert_eq!(certificates.len(), 2);
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        for certificate in &certificates {
            assert_eq!(certificate.origin.initial, certificate.expected);
            assert_eq!(certificate.expected, certificate.replacement);
            assert_eq!(certificate.predecessor_serial, 0);
        }
    } else {
        assert_eq!(
            certificates[0].replacement.block as usize
                * crate::runtime::vm::block_region::BLOCK_SIZE
                + certificates[0].replacement.offset as usize
                + certificates[0].replacement.len as usize,
            certificates[1].replacement.block as usize
                * crate::runtime::vm::block_region::BLOCK_SIZE
                + certificates[1].replacement.offset as usize,
        );
    }
    drop(barrier);
    drop(preparation);
    runtime.set_durable_gc_pending(false)?;
    Ok(())
}

#[test]
fn pgc_epoch_observation_includes_provisional_attempt_without_body_or_manifest() -> Result<()> {
    use crate::runtime::vm::TxLogEntry;
    use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;
    let directory = tempfile::tempdir()?;
    let mut region = FileBackedMemoryBlockRegion::create_for_test(
        &directory.path().join("provisional-pgc"),
        32,
    )?;
    let mut entry = TxLogEntry::new(50, 1, 1 << 1, u32::MAX, 0);
    entry.set_role(crate::runtime::vm::TxLogEntryRole::Gc);
    entry.seal_crc32();
    let stream = region.stream_cursor(persist::PAGED_GC_STREAM);
    let block = region.append_log_entry(stream, entry)?;
    region.flush_log_block(block)?;
    region.fence()?;
    let reader = GcPageReader::from_region_view(&region.view())?;
    assert_eq!(reader.max_observed_pgc_epoch()?, 50);
    assert_eq!(fresh_gc_epoch(reader.max_observed_pgc_epoch()?, 12)?, 51);
    assert_eq!(fresh_gc_epoch(reader.max_observed_pgc_epoch()?, 91)?, 91);
    Ok(())
}
