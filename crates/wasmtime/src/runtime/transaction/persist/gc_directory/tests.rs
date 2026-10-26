use super::*;
use crate::runtime::transaction::durable_gc::directory::{
    DirectoryBuilder, DirectoryEntry, DirectoryRoot,
};
use crate::runtime::transaction::object_heap::encode_object_record_for_test;
use crate::runtime::transaction::type_layout::{StructTraceField, TraceSlotKind};
use crate::runtime::transaction::{ObjectId, ObjectPayload, ObjectValue};
use crate::runtime::vm::block_region::DirectoryCutsCaptureCursor;

fn object(
    log: &mut TxDurableLog,
    id: u64,
    fields: usize,
    commit: bool,
) -> PersistentRecoveredRecordLocation {
    object_in_stream(log, id, fields, commit, 0x2000_0000)
}
fn object_in_stream(
    log: &mut TxDurableLog,
    id: u64,
    fields: usize,
    commit: bool,
    stream: u32,
) -> PersistentRecoveredRecordLocation {
    let payload = encode_object_record_for_test(
        id,
        1,
        101,
        &ObjectPayload::Struct(vec![ObjectValue::I32(7); fields]),
    )
    .unwrap();
    let record = PendingPublication::persistent_object(
        PackedGranuleDomain::TStruct,
        id,
        1,
        101,
        payload.clone(),
    )
    .unwrap();
    let mut sink = log.stream_sink(stream);
    let mut publisher = StreamPublisher::new(&mut sink, stream, id as u32);
    let marker = publisher
        .publish_object_publication_before_commit(&record)
        .unwrap();
    if commit {
        publisher.publish_commit_lp(marker).unwrap();
    }
    PersistentRecoveredRecordLocation {
        object_id: ObjectId { object_index: id },
        version: 1,
        data_block: marker.data_block,
        data_offset: marker.data_offset,
        record_len: payload.len() as u64,
    }
}
fn layout(log: &mut TxDurableLog) {
    log.storage
        .ensure_type_layout(&PersistentTypeLayout::Struct {
            id: TypeLayoutId::new(101).unwrap(),
            fingerprint: 101,
            body_size: 20,
            fields: vec![StructTraceField {
                field_index: 0,
                field_offset: 0,
                value_size: 20,
                kind: TraceSlotKind::Scalar,
            }],
        })
        .unwrap();
}
fn source(log: &TxDurableLog, r: GcObjectRecordRef) -> DirectorySourceRef {
    log.describe_directory_source(PersistentRecoveredRecordLocation {
        object_id: ObjectId {
            object_index: r.object,
        },
        version: r.version,
        data_block: r.block,
        data_offset: r.offset,
        record_len: r.len as u64 - 24,
    })
    .unwrap()
}
fn checkpoint(
    log: &mut TxDurableLog,
    generation: u64,
    entries: &[DirectorySourceRef],
    prior: Option<ClosedLogPosition>,
) -> CommittedDirectoryCheckpoint {
    let mut session = log.begin_directory_checkpoint(generation).unwrap();
    let reader = log.gc_page_reader().unwrap();
    let mut capture = DirectoryCutsCaptureCursor::new(
        StorageIncarnation {
            high: session.incarnation_high,
            low: session.incarnation_low,
        },
        0,
        prior,
    )
    .unwrap();
    let mut cuts = Vec::new();
    let mut done = false;
    for _ in 0..100000 {
        done = reader
            .with_region_view(0, |v| {
                capture.step(v, 1, &mut |c| {
                    cuts.push(c);
                    Ok(())
                })
            })
            .unwrap();
        if done {
            break;
        }
    }
    assert!(done);
    log.certify_directory_capture(&mut session, &capture)
        .unwrap();
    let mut store = log.directory_page_store(&mut session).unwrap();
    let mut builder = DirectoryBuilder::new();
    for r in entries {
        let mut cursor = DirectorySourceValidationCursor::default();
        while !reader
            .validate_directory_source_step(*r, &mut cursor, 1)
            .unwrap()
        {}
        builder
            .push(
                &mut store,
                DirectoryEntry {
                    directory_version: 1,
                    source: *r,
                },
            )
            .unwrap();
    }
    let directory = builder.finish(&mut store).unwrap();
    drop(builder);
    let mut builder = DirectoryCutBuilder::new();
    for c in cuts {
        builder.push(&mut store, c).unwrap();
    }
    let cuts = builder.finish(&mut store).unwrap();
    drop(builder);
    drop(store);
    let m = DirectoryCheckpointManifest {
        incarnation_high: session.incarnation_high,
        incarnation_low: session.incarnation_low,
        generation,
        directory_root: directory.root,
        directory_count: directory.count,
        cuts_root: cuts.root,
        cuts_count: cuts.count,
        relocation_cut: capture.relocation_cut().unwrap(),
        allocation_frontier: 100,
        directory_frontier: 100,
    };
    let mut validation = DirectoryCheckpointValidationCursor::default();
    while !log
        .validate_directory_checkpoint_step(&mut session, m, &mut validation, 1)
        .unwrap()
    {}
    log.publish_directory_checkpoint(&mut session, m).unwrap()
}
fn relocate(log: &mut TxDurableLog, r: GcObjectRecordRef, epoch: u64) -> GcObjectRecordRef {
    let mut copy = log.begin_gc_object_copy(r).unwrap();
    while !log.gc_copy_object_step(&mut copy, 2048).unwrap() {}
    let (replacement, _) = log.finish_gc_object_copy(&copy).unwrap();
    log.publish_gc_relocation_auto(
        GcRelocationRecord {
            expected: r,
            replacement,
        },
        epoch,
    )
    .unwrap();
    replacement
}
fn retire(log: &mut TxDurableLog, a: &CommittedDirectoryCheckpoint) -> GcRetirementReport {
    let m = *a.manifest();
    let directory = DirectoryRoot {
        root: m.directory_root,
        count: m.directory_count,
    };
    let cuts = DirectoryCutRoot {
        root: m.cuts_root,
        count: m.cuts_count,
    };
    let mut pages = log.gc_page_reader().unwrap();
    let mut sources = pages.clone();
    let mut cursor = DirectoryRetirementCursor::new(a);
    let mut total = GcRetirementReport::default();
    for _ in 0..100000 {
        let r = log
            .retire_directory_dependencies_step(
                a,
                &mut cursor,
                1,
                &mut |r| {
                    if r.kind == 1 {
                        return Ok(r == a.anchor().reference);
                    }
                    Ok(directory.contains_page_ref(&mut pages, r)?
                        || cuts.contains_page_ref(&mut pages, r)?)
                },
                &mut |r| directory.contains_source(&mut sources, r),
            )
            .unwrap();
        total.work += r.work;
        total.retired_log_blocks.extend(r.retired_log_blocks);
        total.retired_data_chunks.extend(r.retired_data_chunks);
        if r.done {
            total.done = true;
            break;
        }
    }
    assert!(total.done);
    total
}
#[test]
fn directory_backend_two_moves_physically_retire_history_and_copy_then_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("directory");
    let mut log = TxDurableLog::create_file_backed(&path, 128).unwrap();
    layout(&mut log);
    let l = object(&mut log, 1, 1, true);
    let original = log.describe_gc_object_source(l).unwrap();
    let first = source(&log, original);
    let base = checkpoint(&mut log, 1, &[first], None);
    let copy1 = relocate(&mut log, original, 1);
    // A checkpoint predating the move cannot reclaim protected tail endpoints.
    assert!(
        retire(&mut log, &base)
            .retired_data_chunks
            .iter()
            .all(|b| *b != copy1.chunk)
    );
    log.force_gc_stream_rollover_for_test(GC_RELOCATION_STREAM, true, true)
        .unwrap();
    log.force_gc_stream_rollover_for_test(GC_COPY_STREAM, false, true)
        .unwrap();
    let current = source(&log, copy1);
    let second = checkpoint(&mut log, 2, &[current], None);
    // Keep the independently built raw recovery index across a later move.
    // Its old descriptor remains readable after that source is physically gone;
    // selecting metadata must not materialize the obsolete object backing.
    let stale_index = log
        .recover_region_snapshot()
        .unwrap()
        .unwrap()
        .object_directory
        .unwrap();
    let old_metadata = stale_index
        .get_metadata(ObjectId { object_index: 1 })
        .unwrap()
        .unwrap();
    assert_eq!(old_metadata.source, Some(current));
    let oldcut = second.manifest().relocation_cut.unwrap();
    assert_eq!(oldcut.block_sequence, 0);
    let copy2 = relocate(&mut log, copy1, 2);
    log.force_gc_stream_rollover_for_test(GC_COPY_STREAM, false, true)
        .unwrap();
    log.force_gc_stream_rollover_for_test(GC_DIRECTORY_STREAM, true, true)
        .unwrap();
    let current = source(&log, copy2);
    let third = checkpoint(&mut log, 3, &[current], Some(oldcut));
    let cut = third.manifest().relocation_cut.unwrap();
    assert!(cut.block_sequence > oldcut.block_sequence);
    let before = log.gc_page_reader().unwrap();
    let old_data = before
        .with_region_view(0, |v| {
            let e = v.log_block_entry(oldcut.log_block, oldcut.next_entry - 1)?;
            Ok(v.block_meta(e.data_block)?.chunk_start)
        })
        .unwrap();
    let report = retire(&mut log, &third);
    assert!(report.retired_log_blocks.contains(&oldcut.log_block));
    assert!(!report.retired_log_blocks.contains(&cut.log_block));
    assert!(report.retired_data_chunks.contains(&old_data));
    assert!(report.retired_data_chunks.contains(&copy1.chunk));
    assert!(!report.retired_data_chunks.contains(&copy2.chunk));
    assert!(log.storage.validate_gc_object_ref(copy1).is_err());
    assert!(log.storage.validate_gc_object_ref(copy2).is_ok());
    let id = ObjectId { object_index: 1 };
    assert!(
        stale_index.get(id).is_err(),
        "fixture must reject old source materialization"
    );
    assert_eq!(stale_index.get_metadata(id).unwrap(), Some(old_metadata));
    assert_eq!(
        stale_index.next_metadata_after(None).unwrap(),
        Some(old_metadata)
    );
    assert!(stale_index.next_metadata_after(Some(id)).unwrap().is_none());
    drop(stale_index);
    drop(log);
    let log = TxDurableLog::open_file_backed(&path).unwrap();
    let recovered = log.recover_region_snapshot().unwrap().unwrap();
    assert_eq!(recovered.application_frontier.get(&0x2000_0000), Some(&1));
    let entry = recovered
        .object_directory
        .as_ref()
        .unwrap()
        .get(ObjectId { object_index: 1 })
        .unwrap()
        .unwrap();
    assert_eq!(entry.record_version, 1);
    let record = entry.record_source.unwrap();
    let mut heap = crate::runtime::transaction::object_heap::ObjectHeap::default();
    heap.install_mapped_persistent_record_from_source(
        ObjectId { object_index: 1 },
        crate::runtime::transaction::ObjectKind::Struct,
        1,
        101,
        &record.mapped_source,
        &record.location,
    )
    .unwrap();
    assert_eq!(
        (record.location.data_block, record.location.data_offset),
        (copy2.block, copy2.offset)
    );
    // Current authority remains recoverable with a nonzero retained GCRL prefix.
    assert_eq!(recovered.directory_checkpoint.unwrap().generation, 3);
}
#[test]
fn directory_backend_giant_source_bounds_and_stale_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let mut log = TxDurableLog::create_file_backed(&tmp.path().join("giant"), 64).unwrap();
    let l = object(&mut log, 1, 40000, true);
    assert!(l.record_len > 65536);
    let r = log.describe_directory_source(l).unwrap();
    assert_eq!(DirectorySourceRef::decode(&r.encode()).unwrap(), r);
    let reader = log.gc_page_reader().unwrap();
    let mut c = DirectorySourceValidationCursor::default();
    assert!(!reader.validate_directory_source_step(r, &mut c, 1).unwrap());
    while !reader.validate_directory_source_step(r, &mut c, 1).unwrap() {}
    let mapped = reader.resolve_directory_source(r, &c).unwrap();
    assert_eq!(mapped.location.record_len, l.record_len);
    assert_eq!(
        mapped.location.data_record_offset,
        r.block as u64 * crate::runtime::vm::block_region::BLOCK_SIZE as u64 + r.offset as u64
    );
    // Exercise both resolver contracts through the production heap reader,
    // which checks the outer-header address and reads the actual object bytes.
    let trusted = reader.resolve_authoritative_directory_source(r).unwrap();
    for source in [&mapped, &trusted] {
        let mut heap = crate::runtime::transaction::object_heap::ObjectHeap::default();
        heap.install_mapped_persistent_record_from_source(
            ObjectId {
                object_index: r.object,
            },
            crate::runtime::transaction::ObjectKind::Struct,
            r.version,
            r.layout,
            &source.mapped_source,
            &source.location,
        )
        .unwrap();
    }
    for bad in [
        DirectorySourceRef {
            generation: r.generation + 1,
            ..r
        },
        DirectorySourceRef {
            incarnation_low: r.incarnation_low ^ 1,
            ..r
        },
        DirectorySourceRef {
            record_len: r.record_len + 1,
            ..r
        },
        DirectorySourceRef { kind: 7, ..r },
    ] {
        assert!(
            reader
                .validate_directory_source_step(
                    bad,
                    &mut DirectorySourceValidationCursor::default(),
                    1
                )
                .is_err()
        );
    }
}
#[test]
fn directory_backend_closed_cut_rejects_provisional_and_stale_generation() {
    let tmp = tempfile::tempdir().unwrap();
    let mut log = TxDurableLog::create_file_backed(&tmp.path().join("cuts"), 64).unwrap();
    object(&mut log, 1, 1, true);
    let a = checkpoint(&mut log, 1, &[], None);
    let mut reader = log.gc_page_reader().unwrap();
    let m = *a.manifest();
    let cut = DirectoryCutRoot {
        root: m.cuts_root,
        count: m.cuts_count,
    }
    .get(&mut reader, 0, 0x2000_0000)
    .unwrap()
    .unwrap();
    reader.with_region_view(0, |v| cut.validate(v, 0)).unwrap();
    assert!(
        reader
            .with_region_view(0, |v| ClosedLogPosition {
                log_generation: cut.log_generation + 1,
                ..cut
            }
            .validate(v, 0))
            .is_err()
    );
    object(&mut log, 2, 1, false);
    let reader = log.gc_page_reader().unwrap();
    let mut capture = DirectoryCutsCaptureCursor::new(
        StorageIncarnation {
            high: m.incarnation_high,
            low: m.incarnation_low,
        },
        0,
        None,
    )
    .unwrap();
    let mut rejected = false;
    for _ in 0..10000 {
        match reader.with_region_view(0, |v| capture.step(v, 1, &mut |_| Ok(()))) {
            Err(_) => {
                rejected = true;
                break;
            }
            Ok(true) => break,
            _ => {}
        }
    }
    assert!(rejected);
    assert!(capture.relocation_cut().is_err());
}

fn prepare_empty(
    log: &mut TxDurableLog,
    include_captured_cuts: bool,
) -> (DirectoryCheckpointSession, DirectoryCheckpointManifest) {
    let mut session = log.begin_directory_checkpoint(1).unwrap();
    let reader = log.gc_page_reader().unwrap();
    let mut capture = DirectoryCutsCaptureCursor::new(
        StorageIncarnation {
            high: session.incarnation_high,
            low: session.incarnation_low,
        },
        0,
        None,
    )
    .unwrap();
    let mut cuts = Vec::new();
    loop {
        if reader
            .with_region_view(0, |v| {
                capture.step(v, 1, &mut |c| {
                    cuts.push(c);
                    Ok(())
                })
            })
            .unwrap()
        {
            break;
        }
    }
    log.certify_directory_capture(&mut session, &capture)
        .unwrap();
    let mut store = log.directory_page_store(&mut session).unwrap();
    let directory = DirectoryBuilder::new().finish(&mut store).unwrap();
    let mut builder = DirectoryCutBuilder::new();
    if include_captured_cuts {
        for c in cuts {
            builder.push(&mut store, c).unwrap();
        }
    }
    let cuts = builder.finish(&mut store).unwrap();
    drop(store);
    let m = DirectoryCheckpointManifest {
        incarnation_high: session.incarnation_high,
        incarnation_low: session.incarnation_low,
        generation: 1,
        directory_root: directory.root,
        directory_count: 0,
        cuts_root: cuts.root,
        cuts_count: cuts.count,
        relocation_cut: capture.relocation_cut().unwrap(),
        allocation_frontier: 123,
        directory_frontier: 456,
    };
    (session, m)
}
#[test]
fn directory_backend_missing_captured_stream_never_grants_authority() {
    let tmp = tempfile::tempdir().unwrap();
    let mut log = TxDurableLog::create_file_backed(&tmp.path().join("missing"), 64).unwrap();
    object(&mut log, 1, 1, true);
    let (mut session, m) = prepare_empty(&mut log, false);
    assert!(
        log.validate_directory_checkpoint_step(
            &mut session,
            m,
            &mut DirectoryCheckpointValidationCursor::default(),
            1
        )
        .is_err()
    );
    assert!(log.publish_directory_checkpoint(&mut session, m).is_err());
    let mut cursor = GcManifestScanCursor::default();
    let mut candidates = 0;
    while !cursor.done {
        candidates += log
            .scan_directory_manifests_step(&mut cursor, 1)
            .unwrap()
            .candidates
            .len();
    }
    assert_eq!(candidates, 0);
}
#[test]
fn directory_backend_lost_commit_ack_reopens_actual_empty_checkpoint() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("ack");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    let (mut session, m) = prepare_empty(&mut log, true);
    while !log
        .validate_directory_checkpoint_step(
            &mut session,
            m,
            &mut DirectoryCheckpointValidationCursor::default(),
            1,
        )
        .unwrap()
    {}
    let hook = TxDurableLog::fail_after_next_directory_commit_for_test();
    assert!(log.publish_directory_checkpoint(&mut session, m).is_err());
    drop(hook);
    assert!(log.publish_directory_checkpoint(&mut session, m).is_err());
    drop(log);
    let log = TxDurableLog::open_file_backed(&path).unwrap();
    let recovered = log.recover_region_snapshot().unwrap().unwrap();
    let manifest = recovered.directory_checkpoint.unwrap();
    assert_eq!(manifest, m);
    assert_eq!(recovered.directory_allocation_frontier, 123);
    assert_eq!(recovered.directory_version_frontier, 456);
    assert!(
        recovered
            .object_directory
            .unwrap()
            .next_after(None)
            .unwrap()
            .is_none()
    );
}

#[test]
fn directory_backend_high_application_stream_is_captured_before_empty_base_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("high-stream");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    layout(&mut log);
    object_in_stream(&mut log, 1, 1, true, 0x2000_0000);
    let authority = checkpoint(&mut log, 1, &[], None);
    assert_eq!(authority.manifest().cuts_count, 1);
    let mut reader = log.gc_page_reader().unwrap();
    let cuts = DirectoryCutRoot {
        root: authority.manifest().cuts_root,
        count: authority.manifest().cuts_count,
    };
    assert!(cuts.get(&mut reader, 0, 0x2000_0000).unwrap().is_some());
    drop(log);
    let log = TxDurableLog::open_file_backed(&path).unwrap();
    let recovered = log.recover_region_snapshot().unwrap().unwrap();
    assert_eq!(recovered.application_frontier.get(&0x2000_0000), Some(&1));
    assert!(
        recovered
            .object_directory
            .unwrap()
            .get(ObjectId { object_index: 1 })
            .unwrap()
            .is_none()
    );
}

#[test]
fn directory_backend_fail_before_commit_keeps_old_head_and_is_one_shot() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("before-commit");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    let old = checkpoint(&mut log, 1, &[], None);
    let (mut session, m) = prepare_empty(&mut log, true);
    let mut validation = DirectoryCheckpointValidationCursor::default();
    while !log
        .validate_directory_checkpoint_step(&mut session, m, &mut validation, 1)
        .unwrap()
    {}
    let hook = TxDurableLog::fail_before_next_directory_commit_for_test();
    let err = log
        .publish_directory_checkpoint(&mut session, m)
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("injected failure before durable directory commit")
    );
    assert!(log.publish_directory_checkpoint(&mut session, m).is_err());
    let mut scan = GcManifestScanCursor::default();
    let mut committed = Vec::new();
    while !scan.done {
        committed.extend(
            log.scan_directory_manifests_step(&mut scan, 1)
                .unwrap()
                .candidates,
        );
    }
    assert_eq!(committed, vec![old.anchor()]);
    drop(log);
    let mut log = TxDurableLog::open_file_backed(&path).unwrap();
    assert_eq!(
        log.recover_region_snapshot()
            .unwrap()
            .unwrap()
            .directory_checkpoint,
        Some(*old.manifest())
    );
    // Keep the guard alive: a fresh session succeeds because the fault was consumed.
    let (mut session, m) = prepare_empty(&mut log, true);
    let mut validation = DirectoryCheckpointValidationCursor::default();
    while !log
        .validate_directory_checkpoint_step(&mut session, m, &mut validation, 1)
        .unwrap()
    {}
    let new = log.publish_directory_checkpoint(&mut session, m).unwrap();
    assert_ne!(new.anchor(), old.anchor());
    drop(hook);
}
