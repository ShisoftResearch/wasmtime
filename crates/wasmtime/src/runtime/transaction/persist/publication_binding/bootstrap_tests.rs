//! Real mapped-header and publication tests for bootstrap. No object body is
//! needed to observe an issued name, including empty/provisional stream tails.
use super::*;
use crate::runtime::transaction::persist::gc_control::*;
use crate::runtime::transaction::persist_region_set::MultiRegionDurableLogBackend;
use crate::runtime::vm::block_region::{
    FileBackedMemoryBlockRegion, GC_CARRIER_STREAM, GC_CONTROL_STREAM, ValidatedControlBundle,
    selected_known_fixture,
};

const HIGH: u32 = 0x2000_0040;

fn open(paths: &[std::path::PathBuf]) -> TxDurableLog {
    let regions = paths
        .iter()
        .map(|p| FileBackedMemoryBlockRegion::open_for_test(p).unwrap())
        .collect();
    TxDurableLog::with_backend(
        MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(regions).unwrap(),
    )
}
fn files() -> (tempfile::TempDir, Vec<std::path::PathBuf>) {
    let directory = tempfile::tempdir().unwrap();
    let paths = vec![directory.path().join("zero"), directory.path().join("one")];
    for path in &paths {
        drop(FileBackedMemoryBlockRegion::create_for_test(path, 64).unwrap());
    }
    (directory, paths)
}
fn bind(
    log: &TxDurableLog,
    runtime: &TransactionRegionRuntime,
    txid: u32,
) -> (DurableLogSegment, Arc<BoundPublication>) {
    let target = log.prepare_publication_target(runtime).unwrap();
    let segment = runtime.acquire_log_segment().unwrap();
    target.bind(runtime, segment, txid).unwrap()
}

#[test]
fn bootstrap_unsealed_observes_all_regions_and_empty_object_undo_provisional_headers() {
    let (_directory, paths) = files();
    let mut one = FileBackedMemoryBlockRegion::open_for_test(&paths[1]).unwrap();
    let empty = one.alloc_log_block(HIGH, 0).unwrap();
    one.flush_log_block(empty).unwrap();
    let object = one
        .alloc_data_chunk(0x4000_0000 | (HIGH + 1), 0, 65536)
        .unwrap();
    one.flush_data_chunk(object).unwrap();
    let undo = TMemory::encode_granule_undo_data_record(
        0x1000_0000_0000_0000,
        1,
        PackedGranuleDomain::TMemory as u16,
        0,
        &[0; 8],
    )
    .unwrap();
    let cursor = one.stream_cursor(0x8000_0000 | (HIGH + 2));
    let at = one.append_data_record(cursor, &undo).unwrap();
    one.flush_data_chunk(at.chunk_start_block).unwrap();
    // The highest name has only a provisional LP: committed-only discovery
    // would miss its allocation frontier, despite its genuine physical header.
    let cursor = one.stream_cursor(0x8000_0000 | (HIGH + 3));
    let at = one.append_data_record(cursor, &undo).unwrap();
    one.flush_data_chunk(at.chunk_start_block).unwrap();
    let mut entry = TxLogEntry::new(0x1000_0000_0000_0000, 1, 2, at.data_block, at.data_offset);
    entry.set_role(TxLogEntryRole::TMemoryUndo);
    entry
        .set_data_block_generation(one.view().block_meta(at.data_block).unwrap().generation)
        .unwrap();
    entry.seal_crc32();
    let cursor = one.stream_cursor(HIGH + 3);
    let provisional = one.append_log_entry(cursor, entry).unwrap();
    one.flush_log_block(provisional).unwrap();
    one.fence().unwrap();
    drop(one);
    let log = open(&paths);
    let before = paths
        .iter()
        .map(std::fs::read)
        .collect::<std::io::Result<Vec<_>>>()
        .unwrap();
    let runtime = TransactionRegionRuntime::default();
    let (segment, publication) = bind(&log, &runtime, 1);
    assert!(segment.stream_id() > HIGH + 3);
    assert_eq!(
        publication.scope().unwrap().region,
        0,
        "nonselected region must still contribute high-water"
    );
    assert_eq!(
        paths
            .iter()
            .map(std::fs::read)
            .collect::<std::io::Result<Vec<_>>>()
            .unwrap(),
        before
    );
    drop(publication);
    runtime.release_log_segment_reusable(segment).unwrap();
}

#[test]
fn bootstrap_independent_runtime_aliases_share_unused_issuance_and_capture_floor() {
    let (_directory, paths) = files();
    let a = open(&paths);
    let b = open(&paths);
    let first = TransactionRegionRuntime::default();
    let second = TransactionRegionRuntime::default();
    let (a_segment, a_publication) = bind(&a, &first, 1);
    let (b_segment, b_publication) = bind(&b, &second, 2);
    assert!(b_segment.stream_id() > a_segment.stream_id());
    // No headers were written for either name. The shared floor, rather than
    // physical re-discovery, must remember the other runtime's unused lease.
    drop(a_publication);
    drop(b_publication);
    let permit = first.begin_persistent_gc().unwrap();
    let captured = first.capture_durable_stream_allocator(&permit).unwrap();
    assert!(captured.next_stream_id > b_segment.stream_id());
    drop(permit);
    first.release_log_segment_reusable(a_segment).unwrap();
    second.release_log_segment_reusable(b_segment).unwrap();
    drop(first);
    drop(second);
    // The still-open Native slots retain issuance after every runtime drops.
    let third = TransactionRegionRuntime::default();
    let (c_segment, c_publication) = bind(&a, &third, 3);
    assert!(c_segment.stream_id() > b_segment.stream_id());
    drop(c_publication);
    third.release_log_segment_reusable(c_segment).unwrap();
}

#[test]
fn bootstrap_partial_overlap_rejects_before_file_effects_or_private_issuance() {
    let (_directory, paths) = files();
    let full = open(&paths);
    let runtime = TransactionRegionRuntime::default();
    let (segment, publication) = bind(&full, &runtime, 1);
    drop(publication);
    runtime.release_log_segment_reusable(segment).unwrap();
    let next = runtime.durable_stream_allocator_floor().unwrap();
    let before = paths
        .iter()
        .map(std::fs::read)
        .collect::<std::io::Result<Vec<_>>>()
        .unwrap();
    let partial = open(&paths[..1]);
    let other = TransactionRegionRuntime::default();
    assert!(partial.prepare_publication_target(&other).is_err());
    assert_eq!(runtime.durable_stream_allocator_floor().unwrap(), next);
    assert_eq!(
        paths
            .iter()
            .map(std::fs::read)
            .collect::<std::io::Result<Vec<_>>>()
            .unwrap(),
        before
    );
}

fn publish_root(log: &mut TxDurableLog, runtime: &TransactionRegionRuntime, version: u32) -> u32 {
    let (segment, binding) = bind(log, runtime, version);
    let publication = PendingPublication::persistent_global_root(0, version, [None]).unwrap();
    {
        let mut sink = log.bound_stream_sink(&binding).unwrap();
        let mut publisher = StreamPublisher::new(&mut sink, binding.stream_id(), binding.txid());
        let marker = publisher
            .publish_object_publication_before_commit(&publication)
            .unwrap();
        publisher.publish_commit_lp(marker).unwrap();
    }
    drop(binding);
    runtime.release_log_segment_reusable(segment).unwrap();
    segment.stream_id()
}
fn install(region: &mut FileBackedMemoryBlockRegion, selected: Arc<ValidatedControlBundle>) {
    let policy = region.prepare_append_policy(selected, 0).unwrap();
    region.install_append_policy(policy).unwrap();
    region.refresh_from_image().unwrap();
}

#[test]
fn bootstrap_selected_policy_accepts_two_successive_born_publications() {
    let (_directory, mut region, selected) = selected_known_fixture();
    install(&mut region, Arc::new(selected));
    let mut log = TxDurableLog::with_backend(
        MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(vec![region])
            .unwrap(),
    );
    let runtime = TransactionRegionRuntime::default();
    let first = publish_root(&mut log, &runtime, 1);
    let second = publish_root(&mut log, &runtime, 2);
    assert!(second > first);
    for (stream, version) in [(first, 1), (second, 2)] {
        let entries = log.log_entries_for_region_for_test(0, stream);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].version, version);
        assert_eq!(entries[0].tx_meta & 1, 1);
    }
}

fn append_control(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    txid: u32,
    epoch: u64,
    sequence: u64,
    payload: Vec<u8>,
) {
    let bytes = RecoveredGcRecord {
        stream_id: stream,
        txid,
        epoch,
        sequence,
        payload,
    }
    .encode()
    .unwrap();
    let cursor = region.stream_cursor(0x4000_0000 | stream);
    let at = region.append_data_record(cursor, &bytes).unwrap();
    let mut entry = TxLogEntry::new(epoch, txid, (txid << 1) | 1, at.data_block, at.data_offset);
    entry.set_role(TxLogEntryRole::Gc);
    entry
        .set_data_block_generation(region.view().block_meta(at.data_block).unwrap().generation)
        .unwrap();
    entry.seal_crc32();
    region.flush_data_chunk(at.chunk_start_block).unwrap();
    region.fence().unwrap();
    let cursor = region.stream_cursor(stream);
    let block = region.append_log_entry(cursor, entry).unwrap();
    region.flush_log_block(block).unwrap();
    region.fence().unwrap();
}
fn next_seal(
    region: &mut FileBackedMemoryBlockRegion,
    serial: u64,
    next_stream: u32,
) -> Arc<ValidatedControlBundle> {
    let inventory = ControlPhysicalInventory::scan(&region.view(), 0).unwrap();
    let scope = inventory.scope;
    let mut streams = inventory
        .streams
        .iter()
        .map(|(&stream, physical)| CapturedStream {
            scope,
            stream,
            state: CapturedStreamState::GenesisRetained {
                first_log: physical.logs.first().map(|log| ControlLogPosition {
                    block: log.block,
                    generation: log.generation,
                    sequence: log.sequence,
                    entry: 0,
                }),
                next_log_sequence: physical.next_log_sequence,
                next_object_data_sequence: physical.next_object_sequence,
                next_undo_data_sequence: physical.next_undo_sequence,
            },
        })
        .collect::<Vec<_>>();
    if !streams.iter().any(|stream| stream.stream == 7) {
        streams.push(CapturedStream {
            scope,
            stream: 7,
            state: CapturedStreamState::GenesisRetained {
                first_log: None,
                next_log_sequence: 0,
                next_object_data_sequence: 0,
                next_undo_data_sequence: 0,
            },
        });
    }
    streams.sort_by_key(|stream| (stream.scope, stream.stream));
    let values = vec![
        ControlPayload::CaptureContract(CaptureContract {
            regions: vec![scope],
            streams,
            dependencies: CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
        }),
        ControlPayload::Floors(ControlFloors {
            forgotten_application_commits: 0,
            scope,
            next_object_id: 100,
            next_stream_id: next_stream,
            next_copy_serial: 10,
            next_control_serial: serial + 1,
            next_attempt_nonce: serial + 11,
            next_gc_epoch: 100,
            application_commits: 0,
        }),
    ];
    let id = ControlBatchId {
        scope,
        serial,
        nonce: serial + 10,
    };
    let mut batch = ControlBatchAccumulator::new(id).unwrap();
    for (index, payload) in values.into_iter().enumerate() {
        let carrier = ControlCarrier {
            id,
            ordinal: index as u64 + 1,
            payload,
        };
        append_control(
            region,
            GC_CARRIER_STREAM,
            (serial * 10 + index as u64) as u32,
            id.nonce,
            carrier.ordinal,
            carrier.encode().unwrap(),
        );
        batch.push(carrier).unwrap();
    }
    let (envelope, _) = batch.finish().unwrap();
    append_control(
        region,
        GC_CONTROL_STREAM,
        serial as u32,
        serial,
        serial,
        envelope.encode().unwrap(),
    );
    Arc::new(
        ValidatedControlBundle::read_selected(
            &GcPageReader::from_region_view(&region.view()).unwrap(),
            0,
        )
        .unwrap()
        .unwrap(),
    )
}

#[test]
fn bootstrap_selected_revision_and_floor_advance_rebinds_headerless_alias_lease() {
    let (directory, mut region, selected) = selected_known_fixture();
    install(&mut region, Arc::new(selected));
    let log = TxDurableLog::with_backend(
        MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(vec![region])
            .unwrap(),
    );
    let runtime = TransactionRegionRuntime::default();
    let (old, publication) = bind(&log, &runtime, 1);
    drop(publication); // Retain the real assigned, headerless lease.
    let mut alias =
        FileBackedMemoryBlockRegion::open_for_test(&directory.path().join("birth")).unwrap();
    let floor = old.stream_id() + 100;
    let selected = next_seal(&mut alias, 3, floor);
    let scope = selected.contract().regions[0];
    install(&mut alias, selected);
    // Advance the runtime to seal 3 without issuing a name. A subsequent seal
    // can then legitimately retain the same F while changing full authority.
    log.bootstrap_publication_allocator(&runtime).unwrap();
    let old_revision = alias.append_policy_slot().unwrap().revision().unwrap();
    let selected = next_seal(&mut alias, 4, floor); // Same F, different authority.
    install(&mut alias, selected);
    let revision = alias.append_policy_slot().unwrap().revision().unwrap();
    assert_ne!(revision, old_revision);
    assert!(
        runtime
            .validate_durable_stream_authority(Some(floor), &[(scope, revision)])
            .is_err()
    );
    log.bootstrap_publication_allocator(&runtime).unwrap();
    runtime
        .validate_durable_stream_authority(Some(floor), &[(scope, revision)])
        .unwrap();
    let target = log.prepare_publication_target(&runtime).unwrap();
    let (replacement, publication) = target.bind(&runtime, old, 2).unwrap();
    assert!(replacement.stream_id() >= floor);
    assert_ne!(replacement.stream_id(), old.stream_id());
    assert!(
        runtime
            .retired_log_segment_stream_ids_for_test()
            .unwrap()
            .contains(&old.stream_id())
    );
    drop(publication);
    runtime.release_log_segment_reusable(replacement).unwrap();
}

#[test]
fn bootstrap_runtime_retains_namespace_after_all_native_handles_close() {
    let (_directory, paths) = files();
    let runtime = TransactionRegionRuntime::default();
    let first_stream = {
        let log = open(&paths);
        let (segment, publication) = bind(&log, &runtime, 1);
        let stream = segment.stream_id();
        drop(publication);
        runtime.release_log_segment_reusable(segment).unwrap();
        // No header exists for this name. Every Native mapping and publication
        // closes here; only the object runtime retains namespace ownership.
        stream
    };
    let reopened = open(&paths);
    let alias = open(&paths);
    let (second, second_publication) = bind(&reopened, &runtime, 2);
    let (third, third_publication) = bind(&alias, &runtime, 3);
    assert!(second.stream_id() > first_stream);
    assert!(third.stream_id() > second.stream_id());
    drop(second_publication);
    drop(third_publication);
    runtime.release_log_segment_reusable(second).unwrap();
    runtime.release_log_segment_reusable(third).unwrap();
    drop(reopened);
    drop(alias);
    let reopened_again = open(&paths);
    let (fourth, publication) = bind(&reopened_again, &runtime, 4);
    assert!(fourth.stream_id() > third.stream_id());
    drop(publication);
    runtime.release_log_segment_reusable(fourth).unwrap();
}
