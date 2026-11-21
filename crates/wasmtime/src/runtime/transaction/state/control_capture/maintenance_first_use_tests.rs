//! Real first use of all three maintenance namespaces in region one after a
//! region-zero capture, followed by a cold reopen of the same actual files.
#![cfg(target_os = "linux")]
use super::*;
use crate::runtime::transaction::persist::gc_control::{
    CapturedStreamState, MaintenanceReplacement,
};
use crate::runtime::transaction::persist::{GC_COPY_STREAM, GC_RELOCATION_STREAM, PAGED_GC_STREAM};
use crate::runtime::transaction::persist_region_set::MultiRegionDurableLogBackend;
use crate::runtime::transaction::state::{TransactionPersistentGcConfig, TransactionState};
use crate::runtime::vm::block_region::{
    ControlRegionWriter, FileBackedMemoryBlockRegion, ValidatedControlBundle,
    restore_control_cohort,
};
use std::path::PathBuf;

fn open_cohort(paths: &[PathBuf], selected_region: usize) -> Result<TxDurableLog> {
    let mut regions = paths
        .iter()
        .map(|path| FileBackedMemoryBlockRegion::open_for_test(path))
        .collect::<Result<Vec<_>>>()?;
    let reader = GcPageReader::from_region_views_for_test(
        &regions.iter().map(|r| r.view()).collect::<Vec<_>>(),
    )?;
    restore_control_cohort(
        &reader,
        regions.iter_mut().map(ControlRegionWriter::File).collect(),
    )?;
    let mut backend =
        MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(regions)?;
    backend.select_region_for_test(selected_region)?;
    Ok(TxDurableLog::with_backend(backend))
}

fn hydrate(
    log: &mut TxDurableLog,
    runtime: &TransactionRegionRuntime,
) -> Result<(ObjectTable, u64)> {
    let mut objects = ObjectTable::default();
    let mut epoch_floor = 0;
    log.with_recovered_region_snapshot(&mut |recovered, mapped| {
        let winners = recovered.materialize_reachable_objects_with_roots(&[])?;
        let source = mapped.context("first-use fixture lacks composite source")?;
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
        if let Some(selected) = recovered.selected_control() {
            epoch_floor = selected.floors().map(|f| f.next_gc_epoch).max().unwrap();
        }
        Ok(())
    })?;
    objects.set_shared_region_runtime(Some(runtime.clone()));
    Ok((objects, epoch_floor))
}

fn node(id: u64, value: i32) -> Result<(PendingPublication, u64)> {
    let bytes = encode_object_record_for_test(
        id,
        1,
        101,
        &ObjectPayload::Struct(vec![ObjectValue::I32(value)]),
    )?;
    let len = bytes.len() as u64;
    Ok((
        PendingPublication::persistent_object(PackedGranuleDomain::TStruct, id, 1, 101, bytes)?,
        len,
    ))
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
fn maintenance_region_one_first_use_after_region_zero_capture_survives_cold_reopen() -> Result<()> {
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        return offset_cohort_refusal_and_local_capture();
    }

    let directory = tempfile::tempdir()?;
    let paths = [directory.path().join("zero"), directory.path().join("one")];
    for path in &paths {
        drop(FileBackedMemoryBlockRegion::create_for_test(path, 64)?);
    }
    let first_epoch;
    {
        let runtime = TransactionRegionRuntime::default();
        let mut log = open_cohort(&paths, 0)?;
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
        publish(&mut log, node(1, 11)?.0, 1)?;
        publish(
            &mut log,
            PendingPublication::persistent_global_root(0, 1, [Some(1)])?,
            2,
        )?;
        let (mut objects, floor) = hydrate(&mut log, &runtime)?;
        let handles =
            vec![objects.transaction_ref_handle_for_object_id(ObjectId { object_index: 1 })?];
        let mut state = TransactionState::default();
        state.set_shared_region_runtime(Some(runtime));
        state.gc_epoch_floor = floor;
        state.durable_log = log;
        let progress = state.durable_persistent_gc(
            &mut objects,
            handles.into_iter().map(selected_fixture_handle).collect(),
            TransactionPersistentGcConfig::default(),
            &TransactionConfig::default(),
        )?;
        assert!(progress.complete);
        first_epoch = progress.epoch;
        let selected =
            ValidatedControlBundle::read_selected(&state.durable_log.gc_page_reader()?, 0)?
                .unwrap();
        for stream in [PAGED_GC_STREAM, GC_COPY_STREAM, GC_RELOCATION_STREAM] {
            let state = &selected
                .streams()
                .find(|s| s.scope.region == 1 && s.stream == stream)
                .context("unused region-one maintenance namespace was omitted")?
                .state;
            assert!(
                matches!(
                    state,
                    CapturedStreamState::GenesisRetained {
                        first_log: None,
                        next_log_sequence: 0,
                        next_object_data_sequence: 0,
                        next_undo_data_sequence: 0,
                    }
                ),
                "unused membership must not invent prefix authority"
            );
        }
    }
    // Cold-open the same actual cohort, selecting region one for normal GC
    // pages. No synthetic reader slot, UUID rewrite or raw metadata edit.
    {
        let runtime = TransactionRegionRuntime::default();
        let mut log = open_cohort(&paths, 1)?;
        let (mut objects, floor) = hydrate(&mut log, &runtime)?;
        let mut state = TransactionState::default();
        state.set_shared_region_runtime(Some(runtime.clone()));
        state.gc_epoch_floor = floor;
        state.durable_log = log;
        let new_id = runtime.allocate_persistent_object_id_at_least(2)?;
        assert_eq!(new_id.object_index, 2);
        let (publication, len) = node(2, 22)?;
        let target = state.durable_log.prepare_publication_target(&runtime)?;
        let lease = runtime.acquire_log_segment()?;
        let (lease, binding) = target.bind(&runtime, lease, 1)?;
        let markers = {
            let mut sink = state.durable_log.bound_stream_sink(&binding)?;
            let mut publisher = StreamPublisher::new(&mut sink, lease.stream_id(), 1);
            let markers = publisher.publish_object_publications_before_commit_with_markers(&[
                publication,
                PendingPublication::persistent_global_root(1, 1, [Some(2)])?,
            ])?;
            publisher.publish_commit_lp(*markers.last().unwrap())?;
            markers
        };
        assert_eq!(markers[0].durable_region_index, 1);
        drop(binding);
        runtime.release_log_segment_reusable(lease)?;
        // Install the real live leaf/local publication source, matching the
        // runtime seam rather than substituting cold composite coordinates.
        let leaf = state
            .durable_log
            .gc_page_reader()?
            .with_region_view(1, |view| {
                view.mapped_region_source()
                    .context("region one is not mapped")
            })?;
        let installed = runtime.install_committed_transaction_object_directory_entries([
            PersistentObjectDirectoryEntry {
                object_id: new_id,
                kind: ObjectKind::Struct,
                directory_version: 0,
                record_version: 1,
                type_layout_id: 101,
                runtime_type_index: None,
                record_source: Some(PersistentObjectRecordSource {
                    mapped_source: leaf,
                    location: PersistentObjectRecordLocation {
                        data_block: markers[0].data_block,
                        data_offset: markers[0].data_offset,
                        data_record_offset: u64::from(markers[0].data_block)
                            * crate::runtime::vm::block_region::BLOCK_SIZE as u64
                            + u64::from(markers[0].data_offset),
                        record_len: len,
                    },
                }),
            },
        ])?;
        objects.install_persistent_object_directory_entry(installed.into_iter().next().unwrap())?;
        let handles = [1, 2]
            .map(|id| {
                objects
                    .transaction_ref_handle_for_object_id(ObjectId { object_index: id })
                    .unwrap()
            })
            .to_vec();
        let progress = state.durable_persistent_gc(
            &mut objects,
            handles.into_iter().map(selected_fixture_handle).collect(),
            TransactionPersistentGcConfig::default(),
            &TransactionConfig::default(),
        )?;
        assert!(progress.complete && progress.epoch > first_epoch);
        assert!(progress.copied_objects >= 1 && progress.reused_copy_certificates >= 1);
        let selected =
            ValidatedControlBundle::read_selected(&state.durable_log.gc_page_reader()?, 0)?
                .unwrap();
        let copy = selected
            .copies()
            .find(|w| w.certificate().replacement.object == 2)
            .unwrap();
        assert_eq!(copy.certificate().replacement.region, 1);
        let pgc = selected
            .streams()
            .find(|s| s.scope.region == 1 && s.stream == PAGED_GC_STREAM)
            .unwrap();
        assert!(
            matches!(&pgc.state, CapturedStreamState::SupersededPrefix(p)
            if matches!(p.replacement, MaintenanceReplacement::Pgc { through_epoch } if through_epoch == progress.epoch)
                && p.endpoint.last_log.is_some())
        );
        let relocation = selected
            .streams()
            .find(|s| s.scope.region == 1 && s.stream == GC_RELOCATION_STREAM)
            .unwrap();
        assert!(matches!(relocation.state, CapturedStreamState::Closed(_)));
        let raw = selected
            .streams()
            .find(|s| s.scope.region == 1 && s.stream == GC_COPY_STREAM)
            .unwrap();
        assert!(matches!(raw.state, CapturedStreamState::GenesisRetained {
            next_object_data_sequence, .. } if next_object_data_sequence > 0));
    }
    let runtime = TransactionRegionRuntime::default();
    let mut log = open_cohort(&paths, 0)?;
    let (objects, _) = hydrate(&mut log, &runtime)?;
    for (id, value) in [(1, 11), (2, 22)] {
        assert_eq!(
            objects.payload(ObjectId { object_index: id })?,
            ObjectPayload::Struct(vec![ObjectValue::I32(value)])
        );
    }
    log.with_recovered_region_snapshot(&mut |recovered, _| {
        assert_eq!(recovered.root_object_ids, vec![1, 2]);
        assert_eq!(
            recovered
                .materialize_reachable_objects_with_roots(&[])?
                .len(),
            2
        );
        Ok(())
    })?;
    Ok(())
}
