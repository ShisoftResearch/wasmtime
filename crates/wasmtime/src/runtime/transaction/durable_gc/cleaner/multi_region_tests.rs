//! Exercise the cleaner, not merely the copy primitive, against a nonselected
//! region. Liveness comes from an acknowledged file-backed PGC publication.
use super::*;
use crate::runtime::transaction::durable_gc::{
    GcGraph, GcView, ReadBudget, ScanRead, SliceBudget,
    paged::{MIN_FLUSH_BYTES, PagedDurableGc, PagedGcConfig},
};
use crate::runtime::transaction::object_heap::encode_object_record_for_test;
use crate::runtime::transaction::persist::{
    GC_RELOCATION_STREAM, PAGED_GC_STREAM, PendingPublication, StreamPublisher, TxGcPageStore,
};
use crate::runtime::transaction::persist_region_set::MultiRegionDurableLogBackend;
use crate::runtime::transaction::type_layout::{
    PersistentTypeLayout, StructTraceField, TraceSlotKind, TypeLayoutId,
};
use crate::runtime::transaction::{ObjectPayload, ObjectValue, PersistentRecoveredRecordLocation};
use crate::runtime::vm::PackedGranuleDomain;
use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;
use std::path::PathBuf;

fn open(paths: &[PathBuf]) -> Result<TxDurableLog> {
    let regions = paths
        .iter()
        .map(|path| FileBackedMemoryBlockRegion::open_for_test(path))
        .collect::<Result<Vec<_>>>()?;
    Ok(TxDurableLog::with_backend(
        MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(regions)?,
    ))
}

fn publish_node(log: &mut TxDurableLog, id: u64) -> Result<GcObjectRecordRef> {
    let bytes = encode_object_record_for_test(
        id,
        1,
        101,
        &ObjectPayload::Struct(vec![ObjectValue::I32(70 + id as i32)]),
    )?;
    let record = PendingPublication::persistent_object(
        PackedGranuleDomain::TStruct,
        id,
        1,
        101,
        bytes.clone(),
    )?;
    let marker = {
        let mut sink = log.stream_sink(7);
        let mut publisher = StreamPublisher::new(&mut sink, 7, id as u32);
        let marker = publisher.publish_object_publication_before_commit(&record)?;
        publisher.publish_commit_lp(marker)?;
        marker
    };
    let mut reference = log.describe_gc_object_source(PersistentRecoveredRecordLocation {
        object_id: ObjectId { object_index: id },
        version: 1,
        data_block: marker.data_block,
        data_offset: marker.data_offset,
        record_len: bytes.len() as u64,
    })?;
    // This writer is opened alone only for fixture creation. Its physical file
    // occupies slot one when the actual multi-region backend is constructed.
    reference.region = 1;
    Ok(reference)
}

/// Read the real mapped table using the same trace projection as the runtime
/// graph adapter; only the root manifest is supplied by the fixture.
struct Graph<'a> {
    objects: &'a mut ObjectTable,
    roots: Vec<u64>,
}
impl GcGraph for Graph<'_> {
    type Error = crate::Error;
    fn root_at(&mut self, _: GcView, cursor: u64, budget: ReadBudget) -> Result<ScanRead> {
        if budget.work == 0 || budget.bytes < 8 {
            return Ok(ScanRead::Yield);
        }
        ensure!(cursor <= self.roots.len() as u64, "root cursor exceeds cut");
        let Some(&target) = self.roots.get(cursor as usize) else {
            return Ok(ScanRead::End { bytes: 0, work: 1 });
        };
        ensure!(
            self.objects.is_persistent(ObjectId {
                object_index: target
            })?,
            "nonpersistent root"
        );
        Ok(ScanRead::Item {
            target: Some(target),
            next_cursor: cursor + 1,
            bytes: 8,
            work: 1,
        })
    }
    fn edge_at(
        &mut self,
        _: GcView,
        object: u64,
        cursor: u64,
        budget: ReadBudget,
    ) -> Result<ScanRead> {
        if budget.work == 0 {
            return Ok(ScanRead::Yield);
        }
        let slot = self.objects.trace_persistent_slot(
            ObjectId {
                object_index: object,
            },
            cursor,
            budget.bytes,
        )?;
        if slot.inspected_slots == 0 {
            return Ok(if slot.done {
                ScanRead::End {
                    bytes: slot.bytes_read,
                    work: 1,
                }
            } else {
                ScanRead::Yield
            });
        }
        Ok(ScanRead::Item {
            target: slot.child.map(|id| id.object_index),
            next_cursor: slot.next_cursor,
            bytes: slot.bytes_read,
            work: slot.inspected_slots,
        })
    }
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn mixed_cleaner_two_region_policy_preserves_publication_and_reopen() -> Result<()> {
    #[cfg(feature = "transaction-address-offset")]
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        return direct_native_region_policy();
    }
    use crate::runtime::transaction::persist::RecoveredGcRecord;
    use crate::runtime::vm::TxDataRecordHeader;
    use crate::runtime::vm::block_region::{capture_copy_certificates, discover_streams};
    let directory = tempfile::tempdir()?;
    let paths = vec![directory.path().join("zero"), directory.path().join("one")];
    let mut sources = Vec::new();
    for (region_index, path) in paths.iter().enumerate() {
        let mut seed = TxDurableLog::create_file_backed(path, 64)?;
        seed.ensure_type_layout(&PersistentTypeLayout::Struct {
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
        let mut local = Vec::new();
        for id in 1 + region_index as u64 * 3..=3 + region_index as u64 * 3 {
            let mut source = publish_node(&mut seed, id)?;
            source.region = region_index as u32;
            local.push(source);
        }
        assert!(
            local.iter().all(|source| source.chunk == local[0].chunk),
            "fixture must be genuinely mixed"
        );
        drop(seed);
        // Seal each object-only source tail before publishing any roots.
        let mut region = FileBackedMemoryBlockRegion::open_for_test(path)?;
        let successor = region.alloc_data_chunk(0x4000_0007, 1, 65536)?;
        assert_ne!(successor, local[0].chunk);
        region.flush_data_chunk(successor)?;
        region.fence()?;
        sources.push(local);
    }
    let mut log = open(&paths)?;
    let root_ids = vec![1, 2, 4, 5];
    for (global, id) in root_ids.iter().copied().enumerate() {
        let root = PendingPublication::persistent_global_root(global as u64, 1, [Some(id)])?;
        let mut sink = log.stream_sink(11);
        let mut publisher = StreamPublisher::new(&mut sink, 11, global as u32 + 1);
        let marker = publisher.publish_object_publication_before_commit(&root)?;
        assert_eq!(
            marker.durable_region_index, 0,
            "application routing must stay zero"
        );
        publisher.publish_commit_lp(marker)?;
    }
    let runtime = TransactionRegionRuntime::default();
    let attachment = runtime.attach_store();
    let mut objects = ObjectTable::default();
    let mut roots = Vec::new();
    assert!(
        log.with_recovered_region_snapshot(&mut |recovered, mapped| {
            roots = recovered.root_object_ids.clone();
            assert_eq!(roots, root_ids);
            let winners = recovered.materialize_reachable_objects_with_roots(&[])?;
            assert_eq!(winners.len(), 4);
            let mapped = mapped.context("multi-region mapped source missing")?;
            runtime.install_recovered_type_layouts(&recovered.type_layouts)?;
            runtime
                .install_recovered_persistent_object_directory_entries(&winners, mapped.clone())?;
            objects.rebuild_from_mapped_recovered_object_winners(
                &recovered.type_layouts,
                &winners,
                mapped,
            )?;
            Ok(())
        })?
    );
    objects.set_shared_region_runtime(Some(runtime.clone()));
    let ids = root_ids
        .iter()
        .map(|id| ObjectId { object_index: *id })
        .collect::<Vec<_>>();
    let aliases = ids
        .iter()
        .map(|id| objects.transaction_ref_handle_for_object_id(*id))
        .collect::<Result<Vec<_>>>()?;
    let versions = ids
        .iter()
        .map(|id| objects.version(*id))
        .collect::<Result<Vec<_>>>()?;
    let before = ids
        .iter()
        .map(|id| {
            runtime
                .persistent_object_directory_entry(*id)?
                .context("live entry missing")
        })
        .collect::<Result<Vec<_>>>()?;
    runtime.set_durable_gc_pending(true)?;
    let admission = runtime.begin_durable_gc_with_policy()?;
    runtime.ensure_quiescent_cleaner_admission()?;
    // Persist and recover the completed mark; liveness is never fabricated by
    // the callback passed to the real cleaner.
    let mut gc = PagedDurableGc::new(
        1,
        GcView {
            generation: 1,
            publication_cut: 1,
            birth_frontier: 7,
        },
        7,
        b"mixed-region-fixture",
        PagedGcConfig::default(),
    )?;
    {
        let mut graph = Graph {
            objects: &mut objects,
            roots,
        };
        let mut store = TxGcPageStore::new(&mut log, PAGED_GC_STREAM, 1, 0, 1)?;
        for _ in 0..1000 {
            if gc.complete() {
                break;
            }
            let used = gc.slice(
                &mut graph,
                &mut store,
                SliceBudget {
                    edges: 8,
                    bytes: 4096,
                    work: 8,
                },
            )?;
            if gc.needs_flush() || used.edges == 0 {
                let mut flushed = false;
                for _ in 0..1000 {
                    if gc.flush_step(&mut store, MIN_FLUSH_BYTES)?.done {
                        flushed = true;
                        break;
                    }
                }
                assert!(flushed, "mark flush failed to finish");
            }
        }
    }
    assert!(gc.complete());
    let mut reader = log.gc_page_reader()?;
    let gc = PagedDurableGc::recover_ref(
        &mut reader,
        gc.manifest_ref().context("completed mark not published")?,
        PagedGcConfig::default(),
    )?;
    assert!(gc.complete());
    for id in 1..7 {
        assert_eq!(gc.contains_live(&mut reader, id)?, root_ids.contains(&id));
    }
    let mut context = reader.capture_copy_context()?;
    let mut cleaner = MixedChunkCleaner::new(1);
    let mut copied = 0;
    let mut retired = Vec::new();
    let mut staged = [0; 2];
    let mut saw_pending = [false; 2];
    for _ in 0..10000 {
        let staging_region = match &cleaner.phase {
            Phase::Publish { decision, .. } => Some(decision.expected.region as usize),
            _ => None,
        };
        let report = cleaner.step(
            &mut log,
            &mut objects,
            &runtime,
            &mut context,
            1,
            128,
            &mut |_, object| gc.contains_live(&mut reader, object),
        )?;
        assert!(report.work <= 1);
        assert!(report.bytes_processed <= 128);
        if let Some(region) = staging_region {
            staged[region] += 1;
        }
        if report.copied_objects != 0 {
            assert_eq!(report.copied_objects, 2);
        }
        copied += report.copied_objects;
        retired.extend(report.reclaimed_chunks);
        for region in 0..2 {
            let committed = !log
                .log_entries_for_region_for_test(region, GC_RELOCATION_STREAM)
                .is_empty();
            if !committed {
                saw_pending[region] |= staged[region] > 0;
                // Even after both raw destinations have finished, every old
                // source remains readable until the group's LP is committed.
                for source in &sources[region] {
                    let mut validation = GcObjectValidation::from_reference(*source, false)?;
                    while !log.validate_gc_object_step(&mut validation, 128, 1)?.done {}
                    validation.finish()?;
                }
            }
            for index in region * 2..region * 2 + 2 {
                let current = runtime
                    .persistent_object_directory_entry(ids[index])?
                    .unwrap();
                assert_eq!(same_expected_source(&before[index], &current), !committed);
                assert_eq!(
                    objects.object_id_for_transaction_ref_handle(aliases[index])?,
                    ids[index]
                );
                assert_eq!(objects.version(ids[index])?, versions[index]);
                assert_eq!(
                    objects.payload(ids[index])?,
                    ObjectPayload::Struct(vec![ObjectValue::I32(
                        70 + ids[index].object_index as i32
                    )])
                );
            }
        }
        if report.done {
            break;
        }
    }
    assert!(cleaner.complete());
    assert_eq!(copied, 4);
    assert_eq!(staged, [2, 2]);
    assert_eq!(saw_pending, [true, true]);
    for region in 0..2 {
        assert!(
            retired.contains(&sources[region][0].chunk),
            "source was not physically retired"
        );
        let entries = log.log_entries_for_region_for_test(region, GC_RELOCATION_STREAM);
        assert_eq!(
            entries.len(),
            1,
            "one actual LP must hold both region-local certificates"
        );
        let certificates = reader.with_region_view(region as u32, |view| {
            let entry = entries[0];
            let at = entry.data_block as usize * view.block_size() + entry.data_offset as usize;
            let header = TxDataRecordHeader::from_bytes(view.read(at, 24)?)?;
            let record = RecoveredGcRecord::decode_record(
                &view.read(at, 24 + header.payload_len as usize)?,
                GC_RELOCATION_STREAM,
                entry,
            )?;
            let group = GcCopyCertificate::decode_group(&record.payload)?;
            assert_eq!(
                capture_copy_certificates(view, region as u32, &discover_streams(view)?)?,
                group
            );
            Ok(group)
        })?;
        assert_eq!(certificates.len(), 2);
        assert!(certificates[0].serial < certificates[1].serial);
        for (index, certificate) in certificates.iter().enumerate() {
            assert_eq!(certificate.expected, sources[region][index]);
            assert_eq!(certificate.replacement.region, region as u32);
            assert_ne!(certificate.replacement.chunk, sources[region][index].chunk);
            let after = runtime
                .persistent_object_directory_entry(ids[region * 2 + index])?
                .unwrap();
            assert_eq!(
                after.record_version,
                before[region * 2 + index].record_version
            );
            assert_eq!(
                after.directory_version,
                before[region * 2 + index].directory_version
            );
        }
        // Both live originals and the dead record must be gone physically.
        for source in &sources[region] {
            let mut stale = GcObjectValidation::from_reference(*source, false)?;
            assert!(log.validate_gc_object_step(&mut stale, 4096, 1).is_err());
        }
    }
    drop(reader);
    drop(context);
    drop(before);
    drop(objects);
    drop(admission);
    drop(attachment);
    drop(runtime);
    drop(log);
    let reopened = open(&paths)?;
    assert!(
        reopened.with_recovered_region_snapshot(&mut |recovered, mapped| {
            assert_eq!(recovered.root_object_ids, root_ids);
            let winners = recovered.materialize_reachable_objects_with_roots(&[])?;
            assert_eq!(winners.len(), 4);
            assert_eq!(
                winners
                    .iter()
                    .map(|winner| (winner.object_id, winner.version))
                    .collect::<Vec<_>>(),
                vec![(1, 1), (2, 1), (4, 1), (5, 1)]
            );
            let mut table = ObjectTable::default();
            table.rebuild_from_mapped_recovered_object_winners(
                &recovered.type_layouts,
                &winners,
                mapped.context("reopened mapped source missing")?,
            )?;
            for id in &ids {
                assert_eq!(
                    table.payload(*id)?,
                    ObjectPayload::Struct(vec![ObjectValue::I32(70 + id.object_index as i32)])
                );
            }
            Ok(())
        })?
    );
    Ok(())
}

/// A direct graph needs one native address space. Reject a cohort reservation
/// before changing either file, then publish/recover a supported single-region
/// graph through the real bound publisher (including DIRECT flags/root words).
#[cfg(feature = "transaction-address-offset")]
fn direct_native_region_policy() -> Result<()> {
    use crate::runtime::transaction::object_heap::TxObjectHeader;
    use crate::runtime::transaction::persist::DurableSink;
    use crate::runtime::vm::TxDataRecordHeader;
    use crate::runtime::vm::block_region::BLOCK_SIZE;

    let directory = tempfile::tempdir()?;
    let paths = [directory.path().join("zero"), directory.path().join("one")];
    for path in &paths {
        drop(TxDurableLog::create_file_backed(path, 64)?);
    }
    {
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store();
        let mut log = open(&paths)?;
        let target = log.prepare_publication_target(&runtime)?;
        let segment = runtime.acquire_log_segment()?;
        let (_, binding) = target.bind(&runtime, segment, 1)?;
        let before = paths
            .iter()
            .map(std::fs::read)
            .collect::<std::io::Result<Vec<_>>>()?;
        let error = log
            .bound_stream_sink(&binding)?
            .prepare_direct_records(&[128])
            .expect_err("a direct reservation cannot span native regions");
        assert!(format!("{error:#}").contains("single native region"));
        for (path, bytes) in paths.iter().zip(before) {
            assert_eq!(
                std::fs::read(path)?,
                bytes,
                "rejected reservation changed a region"
            );
        }
        for region in 0..2 {
            assert!(
                log.log_entries_for_region_for_test(region, binding.stream_id())
                    .is_empty()
            );
        }
    }

    let path = directory.path().join("supported");
    {
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store();
        let mut log = TxDurableLog::create_file_backed_for_execution(
            &path,
            64,
            None,
            runtime.storage_execution_owner()?,
        )?;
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
        let bytes = encode_object_record_for_test(
            1,
            1,
            101,
            &ObjectPayload::Struct(vec![ObjectValue::I32(71)]),
        )?;
        let drafts = [
            PendingPublication::persistent_object(PackedGranuleDomain::TStruct, 1, 1, 101, bytes)?,
            PendingPublication::persistent_global_root(0, 1, [Some(1)])?,
        ];
        let target = log.prepare_publication_target(&runtime)?;
        let segment = runtime.acquire_log_segment()?;
        let (_, binding) = target.bind(&runtime, segment, 1)?;
        let markers = {
            let chain_plan = crate::runtime::transaction::persist::test_support::prepare_direct_publication_plan_for_test(&log)?;
            let mut sink = log.bound_stream_sink(&binding)?;
            let mut publisher = StreamPublisher::new(&mut sink, binding.stream_id(), 1)
                .with_direct_chain(chain_plan);
            let markers =
                publisher.publish_object_publications_before_commit_with_markers(&drafts)?;
            publisher.publish_commit_lp(*markers.last().unwrap())?;
            markers
        };
        // Do not keep user admission across maintenance admission.
        drop(binding);
        let reader = log.gc_page_reader()?;
        reader.with_region_view(0, |view| {
            let at = markers[0].data_block as usize * BLOCK_SIZE + markers[0].data_offset as usize;
            let header = TxObjectHeader::read_from_prefix(&view.read(
                at + size_of::<TxDataRecordHeader>(),
                size_of::<TxObjectHeader>(),
            )?)?;
            assert_ne!(
                header.flags
                    & crate::runtime::transaction::direct_address::DIRECT_OBJECT_RECORD_FLAG,
                0
            );
            let root_at =
                markers[1].data_block as usize * BLOCK_SIZE + markers[1].data_offset as usize;
            let outer = TxDataRecordHeader::from_bytes(
                &view.read(root_at, size_of::<TxDataRecordHeader>())?,
            )?;
            assert_eq!(outer.payload_len, 16);
            let root = view.read(root_at + size_of::<TxDataRecordHeader>(), 16)?;
            let expected = crate::runtime::transaction::direct_address::PersistentDirectRef::new(
                at as u64,
                markers[0].data_block_generation,
            )?;
            assert_eq!(
                u64::from_le_bytes(root[..8].try_into().unwrap()),
                expected.as_raw()
            );
            assert_eq!(u64::from_le_bytes(root[8..].try_into().unwrap()), 2);
            Ok(())
        })?;
        runtime.set_durable_gc_pending(true)?;
        let _admission = runtime.begin_durable_gc_with_policy()?;
        let mut context = reader.capture_copy_context()?;
        let mut cleaner = MixedChunkCleaner::new(1);
        let mut objects = ObjectTable::default();
        let before = std::fs::read(&path)?;
        let report = cleaner.step(
            &mut log,
            &mut objects,
            &runtime,
            &mut context,
            1,
            128,
            &mut |_, _| -> Result<bool> {
                bail!("direct cleaner must not enter table liveness/copy protocol")
            },
        )?;
        assert!(report.done);
        assert_eq!((report.copied_objects, report.copied_bytes), (0, 0));
        assert!(report.reclaimed_chunks.is_empty());
        assert_eq!(std::fs::read(&path)?, before);
    }
    let reopened = TxDurableLog::open_file_backed(&path)?;
    let recovered = reopened
        .recover_region_snapshot()?
        .context("native region missing")?;
    assert_eq!(recovered.root_object_ids, vec![1]);
    let winners = recovered.materialize_reachable_objects_with_roots(&[])?;
    assert_eq!(winners.len(), 1);
    assert_eq!(winners[0].object_id, 1);
    let mut table = ObjectTable::default();
    table.rebuild_from_mapped_recovered_object_winners(
        &recovered.type_layouts,
        &winners,
        reopened
            .cloned_mapped_region_source()
            .context("reopened native source missing")?,
    )?;
    assert_eq!(
        table.payload(ObjectId { object_index: 1 })?,
        ObjectPayload::Struct(vec![ObjectValue::I32(71)])
    );
    Ok(())
}
