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

#[test]
fn mixed_cleaner_region_one_preserves_alias_retires_source_and_reopens() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let paths = vec![directory.path().join("zero"), directory.path().join("one")];
    drop(TxDurableLog::create_file_backed(&paths[0], 64)?);
    let mut seed = TxDurableLog::create_file_backed(&paths[1], 64)?;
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
    let source = publish_node(&mut seed, 1)?;
    let dead_source = publish_node(&mut seed, 2)?;
    assert_eq!(
        source.chunk, dead_source.chunk,
        "fixture must be genuinely mixed"
    );
    drop(seed);
    // Seal the object-only source tail without placing a root record in it.
    {
        let mut region = FileBackedMemoryBlockRegion::open_for_test(&paths[1])?;
        let successor = region.alloc_data_chunk(0x4000_0007, 1, 65536)?;
        assert_ne!(successor, source.chunk);
        region.flush_data_chunk(successor)?;
        region.fence()?;
    }
    let mut log = open(&paths)?;
    let root = PendingPublication::persistent_global_root(0, 1, [Some(1)])?;
    {
        let mut sink = log.stream_sink(11);
        let mut publisher = StreamPublisher::new(&mut sink, 11, 1);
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
            assert_eq!(roots, vec![1]);
            let winners = recovered.materialize_reachable_objects_with_roots(&[])?;
            assert_eq!(winners.len(), 1);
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
    let id = ObjectId { object_index: 1 };
    let alias = objects.transaction_ref_handle_for_object_id(id)?;
    let version = objects.version(id)?;
    let before = runtime
        .persistent_object_directory_entry(id)?
        .context("live entry missing")?;
    assert_eq!(
        objects.payload(id)?,
        ObjectPayload::Struct(vec![ObjectValue::I32(71)])
    );
    runtime.set_durable_gc_pending(true)?;
    let admission = runtime.begin_durable_gc_with_policy()?;
    runtime.ensure_quiescent_cleaner_admission()?;
    // Persist and recover the completed mark, so the callback below cannot
    // manufacture liveness from a local set or an unacknowledged staged page.
    let mut gc = PagedDurableGc::new(
        1,
        GcView {
            generation: 1,
            publication_cut: 1,
            birth_frontier: 3,
        },
        3,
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
    assert!(gc.contains_live(&mut reader, 1)?);
    assert!(!gc.contains_live(&mut reader, 2)?);
    let mut context = reader.capture_copy_context()?;
    let mut cleaner = MixedChunkCleaner::new(1);
    let mut copied = 0;
    let mut retired = Vec::new();
    for _ in 0..10000 {
        let report = cleaner.step(
            &mut log,
            &mut objects,
            &runtime,
            &mut context,
            1,
            128,
            &mut |_, object| gc.contains_live(&mut reader, object),
        )?;
        copied += report.copied_objects;
        retired.extend(report.reclaimed_chunks);
        if report.done {
            break;
        }
    }
    assert!(cleaner.complete());
    assert_eq!(copied, 1);
    assert!(
        retired.contains(&source.chunk),
        "source was not physically retired"
    );
    let after = runtime
        .persistent_object_directory_entry(id)?
        .context("relocated entry missing")?;
    assert!(!same_expected_source(&before, &after));
    assert_eq!(after.record_version, before.record_version);
    assert_eq!(after.directory_version, before.directory_version);
    assert_eq!(objects.version(id)?, version);
    assert_eq!(objects.object_id_for_transaction_ref_handle(alias)?, id);
    assert_eq!(
        objects.payload(id)?,
        ObjectPayload::Struct(vec![ObjectValue::I32(71)])
    );
    let mut stale = GcObjectValidation::from_reference(source, false)?;
    assert!(log.validate_gc_object_step(&mut stale, 4096, 1).is_err());
    assert!(
        log.log_entries_for_region_for_test(0, GC_RELOCATION_STREAM)
            .is_empty()
    );
    assert_eq!(
        log.log_entries_for_region_for_test(1, GC_RELOCATION_STREAM)
            .len(),
        1
    );
    let certificates = reader.with_region_view(1, |view| {
        crate::runtime::vm::block_region::capture_copy_certificates(
            view,
            1,
            &crate::runtime::vm::block_region::discover_streams(view)?,
        )
    })?;
    assert_eq!(certificates.len(), 1);
    assert_eq!(certificates[0].expected, source);
    assert_eq!(certificates[0].replacement.region, 1);
    assert_ne!(certificates[0].replacement.chunk, source.chunk);
    let mut dead_stale = GcObjectValidation::from_reference(dead_source, false)?;
    assert!(
        log.validate_gc_object_step(&mut dead_stale, 4096, 1)
            .is_err()
    );
    drop(reader);
    drop(context);
    drop(before);
    drop(after);
    drop(objects);
    drop(admission);
    drop(attachment);
    drop(runtime);
    drop(log);
    let reopened = open(&paths)?;
    assert!(
        reopened.with_recovered_region_snapshot(&mut |recovered, mapped| {
            assert_eq!(recovered.root_object_ids, vec![1]);
            let winners = recovered.materialize_reachable_objects_with_roots(&[])?;
            assert_eq!(winners.len(), 1);
            assert_eq!((winners[0].object_id, winners[0].version), (1, 1));
            let mut table = ObjectTable::default();
            table.rebuild_from_mapped_recovered_object_winners(
                &recovered.type_layouts,
                &winners,
                mapped.context("reopened mapped source missing")?,
            )?;
            assert_eq!(
                table.payload(id)?,
                ObjectPayload::Struct(vec![ObjectValue::I32(71)])
            );
            Ok(())
        })?
    );
    Ok(())
}
