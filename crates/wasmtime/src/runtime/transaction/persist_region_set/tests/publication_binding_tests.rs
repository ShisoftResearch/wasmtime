//! Real-file bound-publication integration. Placement changes are scoped TLS
//! owner changes, exercising the production thread-owned routing decision.
use super::super::*;
use super::*;
use crate::runtime::transaction::TransactionRegionRuntime;
use crate::runtime::transaction::persist::{BoundPublication, DurableSink, encode_data_record};
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, io_measurement};

struct Files {
    _directory: tempfile::TempDir,
    paths: [std::path::PathBuf; 2],
    owner: usize,
    log: TxDurableLog,
}
fn open(paths: &[std::path::PathBuf; 2]) -> (usize, TxDurableLog) {
    let regions = paths
        .iter()
        .map(|path| FileBackedMemoryBlockRegion::open_for_test(path).unwrap())
        .collect();
    let mut backend =
        MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(regions).unwrap();
    backend.selection = RegionSelection::ThreadOwned;
    let owner = backend.backend_id;
    (owner, TxDurableLog::with_backend(backend))
}
fn files() -> Files {
    let directory = tempfile::tempdir().unwrap();
    let paths = [directory.path().join("zero"), directory.path().join("one")];
    for path in &paths {
        drop(FileBackedMemoryBlockRegion::create_for_test(path, 64).unwrap());
    }
    let (owner, log) = open(&paths);
    Files {
        _directory: directory,
        paths,
        owner,
        log,
    }
}
fn bytes(paths: &[std::path::PathBuf; 2]) -> [Vec<u8>; 2] {
    [
        std::fs::read(&paths[0]).unwrap(),
        std::fs::read(&paths[1]).unwrap(),
    ]
}
fn no_writes(action: impl FnOnce()) {
    let _run = io_measurement::begin();
    action();
    let measured = io_measurement::snapshot();
    assert_eq!(measured.write_attempted_calls, 0);
    assert_eq!(measured.flush_attempted_calls, 0);
    assert_eq!(measured.fence_data_attempted_calls, 0);
    assert_eq!(measured.fence_all_attempted_calls, 0);
}
fn bind(files: &Files, runtime: &TransactionRegionRuntime, txid: u32) -> Arc<BoundPublication> {
    let _owner = scoped_thread_owned_region_owner_for_test(files.owner, Some(1));
    let prepared = files.log.prepare_publication_target(runtime).unwrap();
    let segment = runtime.acquire_log_segment().unwrap();
    let (segment, binding) = prepared.bind(runtime, segment, txid).unwrap();
    assert_eq!(binding.stream_id(), segment.stream_id());
    assert_eq!(binding.scope().unwrap().region, 1);
    binding
}
fn graph_publications() -> Vec<PendingPublication> {
    vec![
        test_publication_with(41, 7, test_layout().id().get(), 99),
        PendingPublication::persistent_global_root(0, 1, [Some(41)]).unwrap(),
    ]
}
// Multi-region direct graphs are explicitly refused below. Metadata-only
// publication remains supported and exercises destination stability in both modes.
fn publications() -> Vec<PendingPublication> {
    #[cfg(not(feature = "transaction-address-offset"))]
    return graph_publications();
    #[cfg(feature = "transaction-address-offset")]
    {
        let root = PendingPublication::persistent_global_root(0, 1, [None]).unwrap();
        vec![
            PendingPublication::tmemory_size(None, 0, 7, 9).unwrap(),
            root,
        ]
    }
}

#[cfg(feature = "transaction-address-offset")]
fn assert_direct_refused_without_writes(files: &mut Files, binding: &Arc<BoundPublication>) {
    let before = bytes(&files.paths);
    no_writes(|| {
        let mut sink = files.log.bound_stream_sink(binding).unwrap();
        // Supply the valid format precondition so this still reaches the
        // unsupported multi-region direct-placement check, before any writes.
        let mut publisher = StreamPublisher::new(&mut sink, binding.stream_id(), 11)
            .with_direct_chain(
                crate::runtime::transaction::persist::DirectPublicationPlan {
                    timestamp: 1,
                    ..Default::default()
                },
            );
        let error = publisher
            .publish_object_publications_before_commit_with_markers(&graph_publications())
            .unwrap_err();
        assert!(
            error.to_string().contains("single native region"),
            "{error:#}"
        );
    });
    assert_eq!(bytes(&files.paths), before);
    for region in 0..2 {
        assert!(
            files
                .log
                .log_entries_for_region_for_test(region, binding.stream_id())
                .is_empty()
        );
    }
}

fn assert_reopened(
    paths: &[std::path::PathBuf; 2],
    stream: u32,
    encoded: &[Vec<u8>],
    markers: &[PendingCommitLogEntry],
) {
    use crate::runtime::vm::block_region::{discover_streams, recover_region_with_region_index};
    let zero = FileBackedMemoryBlockRegion::open_for_test(&paths[0]).unwrap();
    let one = FileBackedMemoryBlockRegion::open_for_test(&paths[1]).unwrap();
    assert!(
        discover_streams(&zero.view())
            .unwrap()
            .iter()
            .all(|s| s.stream_id != stream)
    );
    let streams = discover_streams(&one.view()).unwrap();
    let published = streams.iter().find(|s| s.stream_id == stream).unwrap();
    let mut entries = Vec::new();
    for &block in &published.log_blocks {
        let h = one.view().log_block_header(block).unwrap();
        for index in 0..h.entry_count {
            entries.push(one.view().log_block_entry(block, index).unwrap());
        }
    }
    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .all(|entry| entry.validate_crc32() && entry.tx_meta >> 1 == 11)
    );
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.tx_meta & 1 != 0)
            .count(),
        1
    );
    for ((marker, expected), entry) in markers.iter().zip(encoded).zip(&entries) {
        assert_eq!(marker.durable_region_index, 1);
        assert_eq!(marker.receipt.region(), 1);
        assert_eq!(
            (entry.data_block, entry.data_offset),
            (marker.data_block, marker.data_offset)
        );
        let at = marker.data_block as usize * crate::runtime::vm::block_region::BLOCK_SIZE
            + marker.data_offset as usize;
        assert_eq!(one.read(at, expected.len()).unwrap(), *expected);
    }
    let recovered = recover_region_with_region_index(
        &one.view(),
        one.load_type_layout_metadata().unwrap(),
        Default::default(),
        1,
    )
    .unwrap();
    let live = recovered.materialize_reachable_objects().unwrap();
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        assert!(recovered.root_object_ids.is_empty());
        assert!(live.is_empty());
    } else {
        assert_eq!(recovered.root_object_ids, [41]);
        assert_eq!(live.len(), 1);
        assert_eq!((live[0].object_id, live[0].version), (41, 7));
    }
}

#[test]
fn publication_binding_prepare_fixes_actual_file_destination_before_first_data() {
    let mut files = files();
    let runtime = TransactionRegionRuntime::default();
    let prepared = {
        let _owner = scoped_thread_owned_region_owner_for_test(files.owner, Some(1));
        files.log.prepare_publication_target(&runtime).unwrap()
    };
    // Placement changes after prepare, before bind and before any data append.
    let _other = scoped_thread_owned_region_owner_for_test(files.owner, Some(0));
    let segment = runtime.acquire_log_segment().unwrap();
    let (_, binding) = prepared.bind(&runtime, segment, 11).unwrap();
    assert_eq!(binding.scope().unwrap().region, 1);
    let layout = test_layout();
    files.log.ensure_type_layout_for(&binding, &layout).unwrap();
    #[cfg(feature = "transaction-address-offset")]
    assert_direct_refused_without_writes(&mut files, &binding);
    let values = publications();
    let persisted =
        crate::runtime::transaction::persist::test_support::encode_persisted_publications_for_test(
            &values,
            &[],
            |_| bail!("metadata fixture has no external object target"),
        )
        .unwrap();
    let encoded = persisted
        .iter()
        .map(|p| encode_data_record(p).unwrap())
        .collect::<Vec<_>>();
    let stream = binding.stream_id();
    let markers = {
        let mut sink = files.log.bound_stream_sink(&binding).unwrap();
        let mut publisher = StreamPublisher::new(&mut sink, stream, 11);
        let markers = publisher
            .publish_object_publications_before_commit_with_markers(&values)
            .unwrap();
        publisher
            .publish_commit_lp(*markers.last().unwrap())
            .unwrap();
        markers
    };
    drop(binding);
    let paths = files.paths.clone();
    drop(files.log);
    assert_reopened(&paths, stream, &encoded, &markers);
}

#[test]
fn publication_binding_actual_file_destination_stays_fixed_after_data_before_lp() {
    let mut files = files();
    let runtime = TransactionRegionRuntime::default();
    let binding = bind(&files, &runtime, 11);
    files
        .log
        .ensure_type_layout_for(&binding, &test_layout())
        .unwrap();
    let values = publications();
    let persisted =
        crate::runtime::transaction::persist::test_support::encode_persisted_publications_for_test(
            &values,
            &[],
            |_| bail!("metadata fixture has no external object target"),
        )
        .unwrap();
    let encoded = persisted
        .iter()
        .map(|p| encode_data_record(p).unwrap())
        .collect::<Vec<_>>();
    let stream = binding.stream_id();
    let mut markers = Vec::new();
    {
        let _owner = scoped_thread_owned_region_owner_for_test(files.owner, Some(1));
        let mut sink = files.log.bound_stream_sink(&binding).unwrap();
        sink.validate_publication(stream, 11).unwrap();
        let pointers = encoded
            .iter()
            .map(|record| {
                sink.append_data_record(record, DurableDataStream::ObjectPublication)
                    .unwrap()
            })
            .collect::<Vec<_>>();
        sink.flush_data().unwrap();
        sink.fence().unwrap();
        // Both object/root data are durable; LPs have not yet been appended.
        let _other = scoped_thread_owned_region_owner_for_test(files.owner, Some(0));
        for (publication, pointer) in values.iter().zip(pointers) {
            let receipt = sink
                .append_log_entry(
                    stream,
                    publication.logical_id,
                    publication.version,
                    11 << 1,
                    pointer.data_block,
                    pointer.data_offset,
                    pointer.data_block_generation,
                    false,
                    TxLogEntryRole::TObjectPub,
                )
                .unwrap();
            markers.push(PendingCommitLogEntry {
                receipt,
                logical_id: publication.logical_id,
                version: publication.version,
                chunk_start_block: pointer.chunk_start_block,
                data_block: pointer.data_block,
                data_offset: pointer.data_offset,
                data_block_generation: pointer.data_block_generation,
                durable_region_index: pointer.durable_region_index,
                role: TxLogEntryRole::TObjectPub,
            });
        }
        sink.flush_log().unwrap();
        sink.fence().unwrap();
        StreamPublisher::new(&mut sink, stream, 11)
            .publish_commit_lp(*markers.last().unwrap())
            .unwrap();
    }
    drop(binding);
    let paths = files.paths.clone();
    drop(files.log);
    assert_reopened(&paths, stream, &encoded, &markers);
}

#[test]
fn publication_binding_layout_fanout_holds_admission_for_all_actual_regions() {
    let mut files = files();
    let aliases = files
        .paths
        .iter()
        .map(|path| FileBackedMemoryBlockRegion::open_for_test(path).unwrap())
        .collect::<Vec<_>>();
    let slots = aliases
        .iter()
        .map(|alias| alias.append_policy_slot().unwrap())
        .collect::<Vec<_>>();
    for slot in &slots {
        assert_eq!(slot.active_writers_for_test().unwrap(), 0);
    }
    let runtime = TransactionRegionRuntime::default();
    let binding = bind(&files, &runtime, 11);
    for slot in &slots {
        assert_eq!(slot.active_writers_for_test().unwrap(), 1);
    }
    assert!(runtime.begin_persistent_gc().is_err());
    let layout = test_layout();
    for path in &files.paths {
        let image = FileBackedMemoryBlockRegion::open_for_test(path).unwrap();
        assert!(
            image
                .load_type_layout_metadata()
                .unwrap()
                .get(layout.id())
                .is_none()
        );
    }
    let _other = scoped_thread_owned_region_owner_for_test(files.owner, Some(0));
    files.log.ensure_type_layout_for(&binding, &layout).unwrap();
    for path in &files.paths {
        let image = FileBackedMemoryBlockRegion::open_for_test(path).unwrap();
        assert_eq!(
            image.load_type_layout_metadata().unwrap().get(layout.id()),
            Some(&layout)
        );
    }
    // The sink's clone retains admission even after the workspace drops its Arc.
    let sink = files.log.bound_stream_sink(&binding).unwrap();
    drop(binding);
    for slot in &slots {
        assert_eq!(slot.active_writers_for_test().unwrap(), 1);
    }
    assert!(runtime.begin_persistent_gc().is_err());
    drop(sink);
    for slot in &slots {
        assert_eq!(slot.active_writers_for_test().unwrap(), 0);
    }
    assert!(runtime.begin_persistent_gc().is_ok());
}

#[test]
fn publication_binding_foreign_backend_same_storage_is_rejected_before_any_write() {
    let files = files();
    let runtime = TransactionRegionRuntime::default();
    let binding = bind(&files, &runtime, 11);
    let (_other_owner, mut foreign) = open(&files.paths);
    let before = bytes(&files.paths);
    no_writes(|| {
        assert!(foreign.bound_stream_sink(&binding).is_err());
        assert!(
            foreign
                .ensure_type_layout_for(&binding, &test_layout())
                .is_err()
        );
    });
    assert_eq!(bytes(&files.paths), before);
}

#[test]
fn publication_binding_missing_runtime_on_durable_backend_rejects_before_any_write() {
    let files = files();
    let before = bytes(&files.paths);
    no_writes(|| {
        assert!(files.log.prepare_volatile_publication(7, 11).is_err());
    });
    assert_eq!(bytes(&files.paths), before);
}

#[test]
fn publication_binding_wrong_publisher_stream_or_txid_rejects_before_data_append() {
    let mut files = files();
    let runtime = TransactionRegionRuntime::default();
    let binding = bind(&files, &runtime, 11);
    let before = bytes(&files.paths);
    let value = test_publication_with(41, 7, test_layout().id().get(), 99);
    for (stream, txid) in [(binding.stream_id() + 1, 11), (binding.stream_id(), 12)] {
        no_writes(|| {
            let mut sink = files.log.bound_stream_sink(&binding).unwrap();
            let publisher = StreamPublisher::new(&mut sink, stream, txid);
            #[cfg(feature = "transaction-address-offset")]
            let publisher = publisher.with_direct_chain(
                crate::runtime::transaction::persist::DirectPublicationPlan {
                    timestamp: 1,
                    ..Default::default()
                },
            );
            let mut publisher = publisher;
            assert!(
                publisher
                    .publish_object_publication_before_commit(&value)
                    .is_err()
            );
            assert!(
                publisher
                    .publish_object_publications_before_commit_with_markers(core::slice::from_ref(
                        &value
                    ))
                    .is_err()
            );
            assert!(
                publisher
                    .publish_tmemory_undo_before_in_place_write(
                        &crate::runtime::transaction::PendingGranuleUndo::tmemory(0, 1, vec![5; 8])
                    )
                    .is_err()
            );
        });
        assert_eq!(bytes(&files.paths), before);
    }
}

#[test]
fn publication_binding_foreign_runtime_and_oversized_txid_fail_before_any_write() {
    let files = files();
    let runtime = TransactionRegionRuntime::default();
    let foreign = TransactionRegionRuntime::default();
    let before = bytes(&files.paths);
    let _owner = scoped_thread_owned_region_owner_for_test(files.owner, Some(1));
    no_writes(|| {
        let prepared = files.log.prepare_publication_target(&runtime).unwrap();
        let segment = foreign.acquire_log_segment().unwrap();
        assert!(prepared.bind(&foreign, segment, 11).is_err());
        let prepared = files.log.prepare_publication_target(&runtime).unwrap();
        let segment = runtime.acquire_log_segment().unwrap();
        assert!(prepared.bind(&runtime, segment, u32::MAX).is_err());
    });
    assert_eq!(bytes(&files.paths), before);
}

#[test]
fn publication_binding_control_headers_without_installed_policy_reject_admission_before_writes() {
    use crate::runtime::vm::block_region::selected_known_fixture;
    let (directory, image, selected) = selected_known_fixture();
    let path = directory.path().join("birth");
    let before = std::fs::read(&path).unwrap();
    // Do not use production reopen recovery: active control recovery remains
    // deliberately unsupported there. This is an already-opened backend seam.
    let backend =
        MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(vec![image])
            .unwrap();
    let log = TxDurableLog::with_backend(backend);
    let runtime = TransactionRegionRuntime::default();
    no_writes(|| {
        let result = log.prepare_publication_target(&runtime);
        assert!(
            result.is_err(),
            "stored control authority was admitted without installed policy"
        );
    });
    assert_eq!(std::fs::read(&path).unwrap(), before);
    // Failed storage admission must release its already acquired runtime permit.
    assert!(runtime.begin_persistent_gc().is_ok());
    drop(selected);
}

#[test]
fn publication_binding_partial_selected_cohort_rejected_before_io() {
    use crate::runtime::vm::block_region::selected_two_region_fixture;
    let (directory, [first, second], selected) = selected_two_region_fixture();
    assert_eq!(selected.contract().regions.len(), 2);
    let slots = [
        first.append_policy_slot().unwrap(),
        second.append_policy_slot().unwrap(),
    ];
    let paths = [directory.path().join("a"), directory.path().join("b")];
    let before = bytes(&paths);
    // Deliberately expose only file 0 although its installed authority covers
    // both files. Matching the selected batch ID cannot substitute for guards
    // over every ordered scope in that batch.
    let backend =
        MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(vec![first])
            .unwrap();
    let log = TxDurableLog::with_backend(backend);
    let runtime = TransactionRegionRuntime::default();
    no_writes(|| {
        let error = log.prepare_publication_target(&runtime).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("complete selected storage cohort"),
            "{error}"
        );
    });
    assert_eq!(bytes(&paths), before);
    for slot in slots {
        assert_eq!(slot.active_writers_for_test().unwrap(), 0);
    }
    assert!(runtime.begin_persistent_gc().is_ok());
    drop(second);
}

#[test]
fn publication_binding_single_native_region_commits_direct_graph_and_reopens() {
    use crate::runtime::transaction::persist::test_support::{
        PublicationFixture, publish_bound_publications_for_test,
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("single-native");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    log.ensure_type_layout(&test_layout()).unwrap();
    let mut fixture = PublicationFixture::default();
    let markers =
        publish_bound_publications_for_test(&mut log, &mut fixture, 11, &graph_publications())
            .unwrap();
    assert_eq!(markers.len(), 2);
    assert!(
        markers
            .iter()
            .all(|m| m.durable_region_index == 0 && m.receipt.region() == 0)
    );
    drop(log);
    let reopened = TxDurableLog::open_file_backed(&path).unwrap();
    let recovered = reopened.recover_region_snapshot().unwrap().unwrap();
    assert_eq!(recovered.root_object_ids, [41]);
    let live = recovered.materialize_reachable_objects().unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!((live[0].object_id, live[0].version), (41, 7));
}
