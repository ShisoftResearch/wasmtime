//! The same region-one record can be named by live local/leaf coordinates or
//! recovered global/composite coordinates. Descriptor routing authenticates the
//! real backing/range rather than interpreting an integer as a namespace.
use super::*;
use crate::runtime::transaction::persist_region_set::MultiRegionDurableLogBackend;
use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;

#[test]
fn region_one_live_leaf_and_recovered_composite_normalize_to_same_extent() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let zero = directory.path().join("region-zero");
    let one = directory.path().join("region-one");
    let cloned = directory.path().join("cloned-region-one");
    drop(TxDurableLog::create_file_backed(&zero, 32)?);
    let mut seed_log = TxDurableLog::create_file_backed(&one, 32)?;
    seed_log.ensure_type_layout(&PersistentTypeLayout::Struct {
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
    let bytes = encode_object_record_for_test(
        41,
        7,
        101,
        &ObjectPayload::Struct(vec![ObjectValue::I32(99)]),
    )?;
    publish(
        &mut seed_log,
        PendingPublication::persistent_object(PackedGranuleDomain::TStruct, 41, 7, 101, bytes)?,
        1,
    )?;
    publish(
        &mut seed_log,
        PendingPublication::persistent_global_root(0, 1, [Some(41)])?,
        2,
    )?;
    let local_runtime = TransactionRegionRuntime::default();
    let leaf = seed_log.gc_page_reader()?.with_region_view(0, |view| {
        view.mapped_region_source()
            .context("live fixture lacks leaf mapping")
    })?;
    let mut local_objects = ObjectTable::default();
    let mut layouts = None;
    seed_log.with_recovered_region_snapshot(&mut |recovered, _| {
        let winners = recovered.materialize_reachable_objects_with_roots(&[])?;
        assert_eq!(winners.len(), 1);
        local_runtime.install_recovered_type_layouts(&recovered.type_layouts)?;
        layouts = Some(recovered.type_layouts.clone());
        local_runtime
            .install_recovered_persistent_object_directory_entries(&winners, leaf.clone())?;
        local_objects.rebuild_from_mapped_recovered_object_winners(
            &recovered.type_layouts,
            &winners,
            leaf.clone(),
        )?;
        Ok(())
    })?;
    let id = ObjectId { object_index: 41 };
    let live = local_runtime
        .persistent_object_directory_entry(id)?
        .unwrap();
    drop(seed_log);
    std::fs::copy(&one, &cloned)?;
    let regions = vec![
        FileBackedMemoryBlockRegion::open_for_test(&zero)?,
        FileBackedMemoryBlockRegion::open_for_test(&one)?,
    ];
    let backend = MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(regions)?;
    let mut log = TxDurableLog::with_backend(backend);
    let recovered_runtime = TransactionRegionRuntime::default();
    log.with_recovered_region_snapshot(&mut |recovered, mapped| {
        assert_eq!(recovered.root_object_ids, vec![41]);
        let winners = recovered.materialize_reachable_objects_with_roots(&[])?;
        recovered_runtime.install_recovered_type_layouts(&recovered.type_layouts)?;
        recovered_runtime.install_recovered_persistent_object_directory_entries(
            &winners,
            mapped.context("recovered fixture lacks composite")?,
        )?;
        Ok(())
    })?;
    let recovered = recovered_runtime
        .persistent_object_directory_entry(id)?
        .unwrap();
    let local_source = live.record_source.as_ref().unwrap();
    let global_source = recovered.record_source.as_ref().unwrap();
    assert_ne!(
        local_source.location.data_block, global_source.location.data_block,
        "fixture must exercise both numeric coordinate spaces"
    );
    let len = usize::try_from(local_source.location.record_len)?
        .checked_add(24)
        .unwrap();
    assert_eq!(
        local_source
            .mapped_source
            .storage_coordination_key_for_range(
                usize::try_from(local_source.location.data_record_offset)?,
                len
            )?,
        global_source
            .mapped_source
            .storage_coordination_key_for_range(
                usize::try_from(global_source.location.data_record_offset)?,
                len
            )?
    );
    let local = log.describe_gc_resident_object_extent(&live)?.address();
    let global = log
        .describe_gc_resident_object_extent(&recovered)?
        .address();
    assert_eq!(local, global);
    assert_eq!(local.region, 1);
    assert_eq!((local.object, local.version, local.layout), (41, 7, 101));
    assert_eq!(local.block, local_source.location.data_block);

    // Equal stored UUIDs/bytes/local offsets do not authorize a different file.
    let clone = FileBackedMemoryBlockRegion::open_for_test(&cloned)?;
    let mut outside = live.clone();
    outside.record_source.as_mut().unwrap().mapped_source = clone
        .view()
        .mapped_region_source()
        .context("cloned fixture has no mapped source")?;
    assert!(log.describe_gc_resident_object_extent(&outside).is_err());

    // Exercise the actual producer Select on a live local/leaf entry. It must
    // enter region-one ranged validation, not route the local block to zero.
    let runtime = TransactionRegionRuntime::default();
    let _attachment = runtime.attach_store();
    runtime.observe_persistent_object_allocation_frontier(42)?;
    runtime.install_recovered_type_layouts(layouts.as_ref().unwrap())?;
    runtime.install_persistent_object_directory_entries([live])?;
    local_objects.set_shared_region_runtime(Some(runtime.clone()));
    runtime.set_durable_gc_pending(true)?;
    let permit = runtime.begin_durable_gc_for_test()?;
    let mut preparation = PreparedControlCapture::begin(&mut log, &runtime, &permit, 1)?;
    let progress = preparation.step(&mut log, &runtime, &mut local_objects, 64)?;
    assert_eq!(progress.metadata_entries, 1);
    let CopyPhase::Validate { validation, .. } = &preparation.phase else {
        bail!("producer did not select the live region-one source");
    };
    assert_eq!(validation.reference(), local);
    drop(preparation);
    runtime.set_durable_gc_pending(false)?;
    Ok(())
}
