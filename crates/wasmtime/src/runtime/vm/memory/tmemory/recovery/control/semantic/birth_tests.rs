//! Real committed seals and physical headers; no raw membership constructors.
use super::*;
use crate::runtime::transaction::{ObjectPayload, ObjectValue, encode_object_record_for_test};
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};
use crate::runtime::vm::pack_object_granule_id;

fn scope(region: &FileBackedMemoryBlockRegion, index: u32) -> ControlScope {
    let inc = region.storage_incarnation().unwrap();
    ControlScope {
        incarnation_high: inc.high,
        incarnation_low: inc.low,
        region: index,
    }
}
fn genesis(scope: ControlScope, stream: u32) -> CapturedStream {
    CapturedStream {
        scope,
        stream,
        state: CapturedStreamState::GenesisRetained {
            first_log: None,
            next_log_sequence: 0,
            next_object_data_sequence: 0,
            next_undo_data_sequence: 0,
        },
    }
}
fn payloads(regions: &[ControlScope], name_floors: &[u32]) -> Vec<ControlPayload> {
    let mut values = vec![ControlPayload::CaptureContract(CaptureContract {
        regions: regions.to_vec(),
        streams: vec![
            genesis(regions[0], 7),
            genesis(regions[0], GC_CARRIER_STREAM),
            genesis(regions[0], GC_CONTROL_STREAM),
        ],
        dependencies: CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
    })];
    for (&scope, &next_stream_id) in regions.iter().zip(name_floors) {
        values.push(ControlPayload::Floors(ControlFloors {
            forgotten_application_commits: 0,
            scope,
            next_stream_id,
            next_object_id: 100,
            next_copy_serial: 10,
            next_control_serial: 3,
            next_attempt_nonce: 11,
            next_gc_epoch: 10,
            application_commits: 0,
        }));
    }
    values
}
fn append_gc(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    txid: u32,
    epoch: u64,
    sequence: u64,
    payload: Vec<u8>,
) {
    let record = RecoveredGcRecord {
        stream_id: stream,
        txid,
        epoch,
        sequence,
        payload,
    }
    .encode()
    .unwrap();
    let cursor = region.stream_cursor(0x4000_0000 | stream);
    let at = region.append_data_record(cursor, &record).unwrap();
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
fn publish(region: &mut FileBackedMemoryBlockRegion, values: Vec<ControlPayload>) {
    let id = ControlBatchId {
        scope: scope(region, 0),
        serial: 2,
        nonce: 7,
    };
    let mut batch = ControlBatchAccumulator::new(id).unwrap();
    for (index, payload) in values.into_iter().enumerate() {
        let carrier = ControlCarrier {
            id,
            ordinal: index as u64 + 1,
            payload,
        };
        append_gc(
            region,
            GC_CARRIER_STREAM,
            index as u32 + 1,
            id.nonce,
            carrier.ordinal,
            carrier.encode().unwrap(),
        );
        batch.push(carrier).unwrap();
    }
    let (envelope, _) = batch.finish().unwrap();
    append_gc(
        region,
        GC_CONTROL_STREAM,
        1,
        id.serial,
        id.serial,
        envelope.encode().unwrap(),
    );
}
fn read(region: &FileBackedMemoryBlockRegion) -> Result<ValidatedControlBundle> {
    ValidatedControlBundle::read_selected(&GcPageReader::from_region_view(&region.view())?, 0)?
        .context("fixture has no selected seal")
}
/// Shared allocator tests may borrow genuine selected membership from this
/// fixture. Parent can cfgtest-reexport it; no raw receipt minting is exposed.
pub(crate) fn selected_known_fixture() -> (
    tempfile::TempDir,
    FileBackedMemoryBlockRegion,
    ValidatedControlBundle,
) {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("birth"), 128).unwrap();
    let values = payloads(&[scope(&region, 0)], &[8]);
    publish(&mut region, values);
    let bundle = read(&region).unwrap();
    (directory, region, bundle)
}

/// Genuine selected two-file cohort with both writer policies installed.
#[cfg(test)]
pub(crate) fn selected_two_region_fixture() -> (
    tempfile::TempDir,
    [FileBackedMemoryBlockRegion; 2],
    Arc<ValidatedControlBundle>,
) {
    let directory = tempfile::tempdir().unwrap();
    let paths = [directory.path().join("a"), directory.path().join("b")];
    let mut first = FileBackedMemoryBlockRegion::create_for_test(&paths[0], 128).unwrap();
    let mut second = FileBackedMemoryBlockRegion::create_for_test(&paths[1], 128).unwrap();
    let values = payloads(&[scope(&first, 0), scope(&second, 1)], &[8, 12]);
    publish(&mut first, values);
    let reader = GcPageReader::from_region_views_for_test(&[first.view(), second.view()]).unwrap();
    let selected = Arc::new(
        ValidatedControlBundle::read_selected(&reader, 0)
            .unwrap()
            .unwrap(),
    );
    let first_policy = first.prepare_append_policy(selected.clone(), 0).unwrap();
    let second_policy = second.prepare_append_policy(selected.clone(), 1).unwrap();
    first.install_append_policy(first_policy).unwrap();
    second.install_append_policy(second_policy).unwrap();
    first.refresh_from_image().unwrap();
    second.refresh_from_image().unwrap();
    (directory, [first, second], selected)
}
fn install_policy(
    region: &mut FileBackedMemoryBlockRegion,
    bundle: ValidatedControlBundle,
) -> Arc<ValidatedControlBundle> {
    let bundle = Arc::new(bundle);
    let policy = region.prepare_append_policy(bundle.clone(), 0).unwrap();
    region.install_append_policy(policy).unwrap();
    region.refresh_from_image().unwrap();
    bundle
}

// Test-only physical corruption; production allocation/append guards are used
// to construct the valid precursor, then image bytes deliberately violate it.
fn fault_log(region: &mut FileBackedMemoryBlockRegion, block: u32, stream: u32, sequence: u32) {
    let mut header = region.view().log_block_header(block).unwrap();
    header.stream_id = stream;
    header.block_seq = sequence;
    region
        .write(block as usize * BLOCK_SIZE, &header.as_bytes())
        .unwrap();
    let mut meta = region.view().block_meta(block).unwrap();
    meta.owner_thread = stream;
    region
        .write(
            BLOCK_SIZE + block as usize * crate::runtime::vm::block_region::GcBlockMeta::BYTE_LEN,
            &meta.as_bytes(),
        )
        .unwrap();
}

fn append_object(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    object: u64,
    version: u32,
    committed: bool,
) -> u32 {
    let layout = TypeLayoutId::DEFAULT_STRUCT.get();
    let logical = pack_object_granule_id(PackedGranuleDomain::TStruct, object).unwrap();
    let body = encode_object_record_for_test(
        object,
        version,
        layout,
        &ObjectPayload::Struct(vec![ObjectValue::I32(99)]),
    )
    .unwrap();
    let bytes = TMemory::encode_publication_data_record(
        logical,
        version,
        PackedGranuleDomain::TStruct as u16,
        layout,
        &body,
    )
    .unwrap();
    let cursor = region.stream_cursor(0x4000_0000 | stream);
    let at = region.append_data_record(cursor, &bytes).unwrap();
    let mut entry = TxLogEntry::new(
        logical,
        version,
        (version << 1) | u32::from(committed),
        at.data_block,
        at.data_offset,
    );
    entry
        .set_data_block_generation(region.view().block_meta(at.data_block).unwrap().generation)
        .unwrap();
    entry.seal_crc32();
    region.flush_data_chunk(at.chunk_start_block).unwrap();
    region.fence().unwrap();
    let cursor = region.stream_cursor(stream);
    let log = region.append_log_entry(cursor, entry).unwrap();
    region.flush_log_block(log).unwrap();
    region.fence().unwrap();
    log
}
fn events(
    bundle: &ValidatedControlBundle,
    view: &BlockRegionBackendView<'_>,
    stream: u32,
) -> (usize, ScanStatus) {
    let scope = bundle.contract().regions[0];
    let plan = bundle.replay_stream(scope, stream).unwrap().unwrap();
    let mut cursor = plan.cursor(bundle, view).unwrap();
    let empty = PhysicalStream::default();
    let physical = bundle
        .inventory(scope)
        .unwrap()
        .streams
        .get(&stream)
        .unwrap_or(&empty);
    let mut entries = 0;
    loop {
        let progress = cursor
            .step(view, physical, 1, &mut |event| {
                if matches!(event, CommittedScanEvent::Entry { .. }) {
                    entries += 1;
                }
                Ok(())
            })
            .unwrap();
        if progress.status != ScanStatus::More {
            return (entries, progress.status);
        }
    }
}

#[test]
fn birth_selected_union_reopens_post_seal_committed_stream_without_certified_start() {
    let (directory, mut region, old) = selected_known_fixture();
    let old = install_policy(&mut region, old);
    let scope = scope(&region, 0);
    assert!(old.replay_stream(scope, 8).unwrap().is_none());
    assert_eq!(
        old.replay_stream(scope, 7).unwrap().unwrap().kind(),
        StreamReplayKind::Known
    );
    append_object(&mut region, 8, 41, 1, true);
    let path = directory.path().join("birth");
    drop(old);
    drop(region);
    let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let bundle = read(&region).unwrap();
    let plan = bundle.replay_stream(scope, 8).unwrap().unwrap();
    assert_eq!(
        (plan.scope(), plan.stream(), plan.batch(), plan.kind()),
        (scope, 8, bundle.id(), StreamReplayKind::BornUntrimmed)
    );
    assert_eq!(bundle.birth_floor(), 8);
    assert_eq!(
        bundle.replay_streams().count(),
        bundle.streams().count() + 1
    );
    assert!(!bundle.streams().any(|s| s.stream == 8)); // serialized inventory is unchanged
    assert!(bundle.replay_start(scope, 8).is_err()); // no invented closed-prefix authority
    assert_eq!(
        events(&bundle, &region.view(), 8),
        (1, ScanStatus::Exhausted)
    );
}

#[test]
fn birth_selected_rejects_unknown_below_floor_maintenance_and_gaps() {
    for fault in 0..4 {
        let (_dir, mut region, bundle) = selected_known_fixture();
        let _bundle = install_policy(&mut region, bundle);
        match fault {
            0 => {
                let log = append_object(&mut region, 8, 41, 1, true);
                let entry = region.view().log_block_entry(log, 0).unwrap();
                let meta = region.view().block_meta(entry.data_block).unwrap();
                let mut header = region.view().data_chunk_header(meta.chunk_start).unwrap();
                header.stream_id = 0x4000_0000 | 6;
                region
                    .write(meta.chunk_start as usize * BLOCK_SIZE, &header.as_bytes())
                    .unwrap();
                for block in meta.chunk_start..meta.chunk_start + meta.chunk_blocks {
                    let mut span = region.view().block_meta(block).unwrap();
                    span.owner_thread = 0x4000_0000 | 6;
                    region
                        .write(
                            BLOCK_SIZE
                                + block as usize
                                    * crate::runtime::vm::block_region::GcBlockMeta::BYTE_LEN,
                            &span.as_bytes(),
                        )
                        .unwrap();
                }
                fault_log(&mut region, log, 6, 0);
            }
            1 => {
                let log = region.alloc_log_block(8, 0).unwrap();
                fault_log(&mut region, log, GC_COPY_STREAM, 0);
            }
            2 => {
                let log = region.alloc_log_block(8, 0).unwrap();
                fault_log(&mut region, log, 8, 1);
            }
            _ => {
                region.alloc_log_block(8, 0).unwrap();
                let log = region.alloc_log_block(9, 0).unwrap();
                fault_log(&mut region, log, 8, 2);
            }
        }
        region.flush(0, region.view().bytes_len()).unwrap();
        region.fence().unwrap();
        assert!(read(&region).is_err(), "fault {fault}");
    }
}

#[test]
fn birth_selected_empty_object_and_undo_only_streams_have_no_effects() {
    let (_dir, mut region, bundle) = selected_known_fixture();
    let _bundle = install_policy(&mut region, bundle);
    let body = TMemory::encode_publication_data_record(
        pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap(),
        1,
        PackedGranuleDomain::TStruct as u16,
        TypeLayoutId::DEFAULT_STRUCT.get(),
        &[0; 8],
    )
    .unwrap();
    let cursor = region.stream_cursor(0x4000_0000 | 8);
    let object = region.append_data_record(cursor, &body).unwrap();
    // The stream's linear data role is this build's image log.
    let bytes = TMemory::encode_selected_image_data_record_for_test(
        0,
        1,
        PackedGranuleDomain::TMemory as u16,
        0,
        &[0; 8],
    )
    .unwrap();
    let cursor =
        region.stream_cursor(crate::runtime::transaction::logging::IMAGE_LOG_STREAM_TAG | 9);
    let undo = region.append_data_record(cursor, &bytes).unwrap();
    region.flush_data_chunk(object.chunk_start_block).unwrap();
    region.flush_data_chunk(undo.chunk_start_block).unwrap();
    region.fence().unwrap();
    let bundle = read(&region).unwrap();
    for stream in [8, 9] {
        assert_eq!(
            bundle
                .replay_stream(scope(&region, 0), stream)
                .unwrap()
                .unwrap()
                .kind(),
            StreamReplayKind::BornUntrimmed
        );
        assert_eq!(
            events(&bundle, &region.view(), stream),
            (0, ScanStatus::Exhausted)
        );
    }
}

#[test]
fn birth_selected_accepts_real_first_log_generations_zero_and_one() {
    for generation in [0, 1] {
        let (_dir, mut region, bundle) = selected_known_fixture();
        if generation == 1 {
            // Retire unpublished scratch DATA, not an untrimmed app log.
            let scratch = region
                .alloc_data_chunk(0x4000_0000 | GC_COPY_STREAM, 0, 64)
                .unwrap();
            region
                .retire_chunk_for_gc(scratch, BlockKind::ObjectData)
                .unwrap();
        }
        let _bundle = install_policy(&mut region, bundle);
        let log = region.alloc_log_block(8, 0).unwrap();
        assert_eq!(
            region.view().block_meta(log).unwrap().generation,
            generation
        );
        region.flush_log_block(log).unwrap();
        region.fence().unwrap();
        let bundle = read(&region).unwrap();
        assert_eq!(
            events(&bundle, &region.view(), 8),
            (0, ScanStatus::Exhausted)
        );
    }
}

#[test]
fn birth_selected_scans_provisional_tail_and_rejects_its_corrupt_metadata() {
    let (_dir, mut region, old) = selected_known_fixture();
    let _old = install_policy(&mut region, old);
    let log = append_object(&mut region, 8, 41, 1, false);
    let bundle = read(&region).unwrap();
    assert_eq!(
        events(&bundle, &region.view(), 8),
        (0, ScanStatus::AwaitingCommit)
    );
    // Neither an unfinished transaction nor empty callbacks may hide bad LPs.
    region
        .write(
            log as usize * BLOCK_SIZE + size_of::<LogBlockHeader>(),
            &[255; size_of::<TxLogEntry>()],
        )
        .unwrap();
    region.flush_log_block(log).unwrap();
    region.fence().unwrap();
    assert!(read(&region).is_err());
}

#[test]
fn birth_selected_all_versions_ordinary_origin_conflicts_are_not_hidden() {
    let (_dir, mut region, old) = selected_known_fixture();
    let _old = install_policy(&mut region, old);
    append_object(&mut region, 8, 41, 1, true);
    append_object(&mut region, 9, 41, 1, true);
    append_object(&mut region, 10, 41, 2, true);
    assert!(read(&region).is_err());
}

#[test]
fn birth_selected_cross_bundle_wrong_scope_and_changed_inventory_are_errors() {
    let (_dir, mut region, old) = selected_known_fixture();
    let _old = install_policy(&mut region, old);
    append_object(&mut region, 8, 41, 1, true);
    let first = read(&region).unwrap();
    let second = read(&region).unwrap(); // even a new bundle for the SAME seal
    let scope = scope(&region, 0);
    let plan = first.replay_stream(scope, 8).unwrap().unwrap();
    assert!(plan.cursor(&second, &region.view()).is_err());
    let mut foreign = scope;
    foreign.region = 1;
    assert!(first.replay_stream(foreign, 8).is_err());
    assert!(first.inventory(foreign).is_err());
    let mut wrong_incarnation = scope;
    wrong_incarnation.incarnation_high ^= 1;
    assert!(first.replay_stream(wrong_incarnation, 8).is_err());
    let mut truncated = PhysicalInventory::scan(&region.view(), 0).unwrap();
    truncated.streams.get_mut(&8).unwrap().logs.clear();
    assert!(
        first
            .validate_inventory(&region.view(), &truncated)
            .is_err()
    );
    append_object(&mut region, 8, 42, 2, true); // same block, new entry count
    assert!(plan.cursor(&first, &region.view()).is_err());
    let fresh = PhysicalInventory::scan(&region.view(), 0).unwrap();
    assert!(first.validate_inventory(&region.view(), &fresh).is_err());
    let current = read(&region).unwrap();
    append_object(&mut region, 9, 43, 3, true); // wholly new key in a stale session
    let fresh = PhysicalInventory::scan(&region.view(), 0).unwrap();
    assert!(current.validate_inventory(&region.view(), &fresh).is_err());
}

#[test]
fn birth_selected_known_closed_skips_readable_covered_sequence_zero() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("known"), 128).unwrap();
    let log = append_object(&mut region, 7, 41, 1, true);
    let mut values = payloads(&[scope(&region, 0)], &[8]);
    if let ControlPayload::CaptureContract(c) = &mut values[0] {
        c.streams[0].state = CapturedStreamState::Closed(ControlCut {
            scope: c.regions[0],
            stream: 7,
            closed: ControlLogPosition {
                block: log,
                generation: region.view().block_meta(log).unwrap().generation,
                sequence: 0,
                entry: 1,
            },
            final_txid: 1,
            application_commits: 1,
            next_object_data_sequence: 1,
            next_undo_data_sequence: 0,
            resume: ControlResume::FullyRetiredEmpty {
                next_log_sequence: 1,
            },
        });
    }
    if let ControlPayload::Floors(f) = &mut values[1] {
        f.application_commits = 1;
    }
    publish(&mut region, values);
    let bundle = read(&region).unwrap();
    assert_eq!(
        bundle
            .replay_stream(scope(&region, 0), 7)
            .unwrap()
            .unwrap()
            .kind(),
        StreamReplayKind::Known
    );
    assert_eq!(
        events(&bundle, &region.view(), 7),
        (0, ScanStatus::Exhausted)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn birth_selected_global_max_scoped_floor_and_cross_region_old_name() {
    use crate::runtime::transaction::{TMemoryRegionConfig, TxDurableLog};
    for (target, stream, accepted) in [(0, 8, false), (1, 7, false), (1, 12, true)] {
        let directory = tempfile::tempdir().unwrap();
        let paths = [directory.path().join("a"), directory.path().join("b")];
        let mut first = FileBackedMemoryBlockRegion::create_for_test(&paths[0], 128).unwrap();
        let mut second = FileBackedMemoryBlockRegion::create_for_test(&paths[1], 128).unwrap();
        let scopes = [scope(&first, 0), scope(&second, 1)];
        let values = payloads(&scopes, &[8, 12]);
        publish(&mut first, values);
        // Both scopes derive policy from the same genuine selected bundle.
        // A name absent in one scope is still subject to the GLOBAL birth floor.
        let selected_reader = {
            let log = TxDurableLog::open_file_backed_regions_for_test(vec![
                TMemoryRegionConfig::new_for_test(&paths[0], 0x5570_0000_0000, 128 * BLOCK_SIZE),
                TMemoryRegionConfig::new_for_test(&paths[1], 0x5570_0800_0000, 128 * BLOCK_SIZE),
            ])
            .unwrap();
            log.gc_page_reader().unwrap()
        };
        let selected = Arc::new(
            ValidatedControlBundle::read_selected(&selected_reader, 0)
                .unwrap()
                .unwrap(),
        );
        drop(selected_reader);
        let first_policy = first.prepare_append_policy(selected.clone(), 0).unwrap();
        let second_policy = second.prepare_append_policy(selected, 1).unwrap();
        first.install_append_policy(first_policy).unwrap();
        second.install_append_policy(second_policy).unwrap();
        first.refresh_from_image().unwrap();
        second.refresh_from_image().unwrap();
        let region = if target == 0 { &mut first } else { &mut second };
        let log = append_object(region, 12, 41, 1, true);
        if !accepted {
            // Deliberate persisted-image fault after a valid guarded append;
            // never bypass production birth checks to build the negative case.
            let entry = region.view().log_block_entry(log, 0).unwrap();
            let meta = region.view().block_meta(entry.data_block).unwrap();
            let mut header = region.view().data_chunk_header(meta.chunk_start).unwrap();
            header.stream_id = 0x4000_0000 | stream;
            region
                .write(meta.chunk_start as usize * BLOCK_SIZE, &header.as_bytes())
                .unwrap();
            for block in meta.chunk_start..meta.chunk_start + meta.chunk_blocks {
                let mut span = region.view().block_meta(block).unwrap();
                span.owner_thread = 0x4000_0000 | stream;
                region
                    .write(
                        BLOCK_SIZE
                            + block as usize
                                * crate::runtime::vm::block_region::GcBlockMeta::BYTE_LEN,
                        &span.as_bytes(),
                    )
                    .unwrap();
            }
            fault_log(region, log, stream, 0);
        }
        first.flush(0, first.view().bytes_len()).unwrap();
        first.fence().unwrap();
        second.flush(0, second.view().bytes_len()).unwrap();
        second.fence().unwrap();
        drop(first);
        drop(second);
        let result = TxDurableLog::open_file_backed_regions_for_test(vec![
            TMemoryRegionConfig::new_for_test(&paths[0], 0x5570_0000_0000, 128 * BLOCK_SIZE),
            TMemoryRegionConfig::new_for_test(&paths[1], 0x5570_0800_0000, 128 * BLOCK_SIZE),
        ])
        .and_then(|log| {
            // Production open now performs selected admission itself. The
            // deliberately corrupted below-F name may fail there, before a
            // second explicit semantic read. Both enforce the same invariant.
            let reader = log.gc_page_reader()?;
            ValidatedControlBundle::read_selected(&reader, 0)
        });
        assert_eq!(result.is_ok(), accepted, "target {target} stream {stream}");
        if accepted {
            let bundle = result.unwrap().unwrap();
            assert_eq!(bundle.birth_floor(), 12);
            let plan = bundle
                .replay_stream(scopes[target], stream)
                .unwrap()
                .unwrap();
            assert_eq!(plan.kind(), StreamReplayKind::BornUntrimmed);
        }
    }
}
