use super::*;
use crate::runtime::transaction::ObjectValue;
use crate::runtime::transaction::persist::GcPageReader;
use crate::runtime::transaction::persist::gc_control::*;

fn scope(region: &FileBackedMemoryBlockRegion) -> ControlScope {
    let inc = region.storage_incarnation().unwrap();
    ControlScope {
        incarnation_high: inc.high,
        incarnation_low: inc.low,
        region: 0,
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
fn values(region: &FileBackedMemoryBlockRegion, serial: u64) -> Vec<ControlPayload> {
    let scope = scope(region);
    vec![
        ControlPayload::CaptureContract(CaptureContract {
            regions: vec![scope],
            streams: vec![
                genesis(scope, 7),
                genesis(scope, GC_CARRIER_STREAM),
                genesis(scope, GC_CONTROL_STREAM),
            ],
            dependencies: CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
        }),
        ControlPayload::Floors(ControlFloors {
            forgotten_application_commits: 0,
            scope,
            next_object_id: 100,
            next_stream_id: 8,
            next_copy_serial: 10,
            next_control_serial: serial + 1,
            next_attempt_nonce: serial + 101,
            next_gc_epoch: 10,
            application_commits: 0,
        }),
    ]
}
fn append_gc(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    serial: u64,
    ordinal: u64,
    payload: Vec<u8>,
) {
    let txid = u32::try_from(serial * 100 + ordinal).unwrap();
    let epoch = if stream == GC_CARRIER_STREAM {
        serial + 100
    } else {
        serial
    };
    let record = RecoveredGcRecord {
        stream_id: stream,
        txid,
        epoch,
        sequence: ordinal,
        payload,
    }
    .encode()
    .unwrap();
    let cursor = region.stream_cursor(0x4000_0000 | stream);
    let at = region.append_data_record(cursor, &record).unwrap();
    let mut entry = TxLogEntry::new(epoch, txid, (txid << 1) | 1, at.data_block, at.data_offset);
    entry.set_role(TxLogEntryRole::Gc);
    entry
        .set_data_block_generation(region.block_meta(at.data_block).unwrap().generation)
        .unwrap();
    entry.seal_crc32();
    region.flush_data_chunk(at.chunk_start_block).unwrap();
    region.fence().unwrap();
    let cursor = region.stream_cursor(stream);
    let block = region.append_log_entry(cursor, entry).unwrap();
    region.flush_log_block(block).unwrap();
    region.fence().unwrap();
}
fn publish(
    region: &mut FileBackedMemoryBlockRegion,
    serial: u64,
    values: Vec<ControlPayload>,
) -> Arc<ValidatedControlBundle> {
    let id = ControlBatchId {
        scope: scope(region),
        serial,
        nonce: serial + 100,
    };
    let mut batch = ControlBatchAccumulator::new(id).unwrap();
    for (i, payload) in values.into_iter().enumerate() {
        let carrier = ControlCarrier {
            id,
            ordinal: i as u64 + 1,
            payload,
        };
        append_gc(
            region,
            GC_CARRIER_STREAM,
            serial,
            carrier.ordinal,
            carrier.encode().unwrap(),
        );
        batch.push(carrier).unwrap();
    }
    let (envelope, _) = batch.finish().unwrap();
    append_gc(
        region,
        GC_CONTROL_STREAM,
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
fn fresh() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let dir = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("policy"), 128).unwrap();
    (dir, region)
}
/// The stream tag of this build's image log: the control protocol's linear
/// data role (undo chunks, or Redo image chunks).
const IMAGE: u32 = crate::runtime::transaction::logging::IMAGE_LOG_STREAM_TAG;

/// An image record of this build's image log, or an object publication.
fn bytes(image: bool) -> Vec<u8> {
    if image {
        TMemory::encode_selected_image_data_record_for_test(
            0,
            1,
            PackedGranuleDomain::TMemory as u16,
            0,
            &[0; 8],
        )
        .unwrap()
    } else {
        TMemory::encode_publication_data_record(
            pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap(),
            1,
            PackedGranuleDomain::TStruct as u16,
            1,
            &[0; 8],
        )
        .unwrap()
    }
}
fn install(region: &mut FileBackedMemoryBlockRegion, bundle: Arc<ValidatedControlBundle>) {
    let policy = region.prepare_append_policy(bundle, 0).unwrap();
    region.install_append_policy(policy).unwrap();
    region.refresh_from_image().unwrap();
}
fn ordinary(region: &mut FileBackedMemoryBlockRegion, stream: u32, version: u32) -> u32 {
    let logical = pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap();
    let inner = crate::runtime::transaction::encode_object_record_for_test(
        41,
        version,
        TypeLayoutId::DEFAULT_STRUCT.get(),
        &ObjectPayload::Struct(vec![ObjectValue::I32(version as i32)]),
    )
    .unwrap();
    let record = TMemory::encode_publication_data_record(
        logical,
        version,
        PackedGranuleDomain::TStruct as u16,
        TypeLayoutId::DEFAULT_STRUCT.get(),
        &inner,
    )
    .unwrap();
    let cursor = region.stream_cursor(0x4000_0000 | stream);
    let at = region.append_data_record(cursor, &record).unwrap();
    region.flush_data_chunk(at.chunk_start_block).unwrap();
    region.fence().unwrap();
    let mut entry = TxLogEntry::new(
        logical,
        version,
        (version << 1) | 1,
        at.data_block,
        at.data_offset,
    );
    entry
        .set_data_block_generation(region.block_meta(at.data_block).unwrap().generation)
        .unwrap();
    entry.seal_crc32();
    let cursor = region.stream_cursor(stream);
    let block = region.append_log_entry(cursor, entry).unwrap();
    region.flush_log_block(block).unwrap();
    region.fence().unwrap();
    block
}

#[test]
fn append_policy_selected_repeated_append_refresh_and_birth() {
    let (_dir, mut region) = fresh();
    let payloads = values(&region, 2);
    let selected = publish(&mut region, 2, payloads);
    install(&mut region, selected);
    for stream in [7, 8] {
        for version in 1..=2 {
            ordinary(&mut region, stream, version);
            let cursor = region.stream_cursor(0x4000_0000 | stream);
            let at = region.append_data_record(cursor, &bytes(false)).unwrap();
            region.flush_data_chunk(at.chunk_start_block).unwrap();
            region.fence().unwrap();
            region.refresh_from_image().unwrap();
            assert_eq!(
                region
                    .data_chunk_header(at.chunk_start_block)
                    .unwrap()
                    .stream_id,
                0x4000_0000 | stream
            );
        }
    }
    let cursor = region.stream_cursor(0x4000_0000 | 6);
    assert!(region.append_data_record(cursor, &bytes(false)).is_err());
}

fn closed_fixture(
    required: bool,
) -> (
    tempfile::TempDir,
    FileBackedMemoryBlockRegion,
    Arc<ValidatedControlBundle>,
    Option<u32>,
) {
    let (dir, mut region) = fresh();
    let log = ordinary(&mut region, 7, 1);
    let cursor = region.stream_cursor(IMAGE | 7);
    region.append_data_record(cursor, &bytes(true)).unwrap();
    let closed = ControlLogPosition {
        block: log,
        generation: region.block_meta(log).unwrap().generation,
        sequence: 0,
        entry: 1,
    };
    let (resume, successor) = if required {
        let block = region.alloc_log_block(7, 1).unwrap();
        let p = ControlLogPosition {
            block,
            generation: region.block_meta(block).unwrap().generation,
            sequence: 1,
            entry: 0,
        };
        (
            ControlResume::RetiredThroughBlock { first_retained: p },
            Some(block),
        )
    } else {
        (
            ControlResume::FullyRetiredEmpty {
                next_log_sequence: 1,
            },
            None,
        )
    };
    let mut payloads = values(&region, 2);
    if let ControlPayload::CaptureContract(c) = &mut payloads[0] {
        c.streams[0].state = CapturedStreamState::Closed(ControlCut {
            scope: c.regions[0],
            stream: 7,
            closed,
            final_txid: 1,
            application_commits: 1,
            next_object_data_sequence: 1,
            next_undo_data_sequence: 1,
            resume,
        });
    }
    if let ControlPayload::Floors(f) = &mut payloads[1] {
        f.application_commits = 1;
    }
    let bundle = publish(&mut region, 2, payloads);
    (dir, region, bundle, successor)
}

#[test]
fn append_policy_closed_empty_seeds_all_roles_and_excludes_covered_readable_tail() {
    let (_dir, mut region, bundle, _) = closed_fixture(false);
    let old = region.streams.get(&7).unwrap().current_log_block_start;
    install(&mut region, bundle);
    assert!(
        region
            .streams
            .get(&7)
            .unwrap()
            .current_log_block_start
            .is_none()
    );
    assert_eq!(region.streams.get(&7).unwrap().next_log_block_seq, 1);
    for tag in [0x4000_0000, IMAGE] {
        let state = region.streams.get(&(tag | 7)).unwrap();
        assert_eq!(state.next_data_chunk_seq, 1);
        assert!(state.current_data_chunk_start.is_none());
        let cursor = region.stream_cursor(tag | 7);
        let at = region
            .append_data_record(cursor, &bytes(tag == IMAGE))
            .unwrap();
        assert_eq!(
            region
                .data_chunk_header(at.chunk_start_block)
                .unwrap()
                .chunk_seq,
            1
        );
    }
    let block = ordinary(&mut region, 7, 2);
    assert_ne!(Some(block), old);
    assert_eq!(region.log_block_header(block).unwrap().block_seq, 1);
    region.refresh_from_image().unwrap();
    ordinary(&mut region, 7, 3);
}

#[test]
fn append_policy_missing_required_tail_fails_before_any_rebuild_mutation() {
    let (_dir, mut region, bundle, tail) = closed_fixture(true);
    install(&mut region, bundle);
    let tail = tail.unwrap();
    let offset = region.block_meta_offset(tail as usize).unwrap();
    let mut meta = region.block_meta(tail).unwrap();
    meta.generation += 1;
    // Actual persisted image fault, not a made-up CertifiedStreamStart.
    region.write(offset, &meta.as_bytes()).unwrap();
    let before = region
        .view()
        .read(0, region.view().bytes_len())
        .unwrap()
        .to_vec();
    assert!(region.refresh_from_image().is_err());
    assert_eq!(
        region.view().read(0, region.view().bytes_len()).unwrap(),
        before
    );
}

#[test]
fn append_policy_closed_maintenance_roles_excluded_without_retirement_authority() {
    let (_dir, mut region) = fresh();
    let payloads = values(&region, 2);
    let first = publish(&mut region, 2, payloads);
    install(&mut region, first);
    let old = region
        .streams
        .get(&(0x4000_0000 | GC_CARRIER_STREAM))
        .unwrap()
        .current_data_chunk_start
        .unwrap();
    let log = region
        .streams
        .get(&GC_CARRIER_STREAM)
        .unwrap()
        .current_log_block_start
        .unwrap();
    let header = region.log_block_header(log).unwrap();
    let last = region
        .view()
        .log_block_entry(log, header.entry_count - 1)
        .unwrap();
    let mut payloads = values(&region, 3);
    if let ControlPayload::CaptureContract(c) = &mut payloads[0] {
        c.streams[1].state = CapturedStreamState::Closed(ControlCut {
            scope: c.regions[0],
            stream: GC_CARRIER_STREAM,
            closed: ControlLogPosition {
                block: log,
                generation: region.block_meta(log).unwrap().generation,
                sequence: header.block_seq,
                entry: header.entry_count,
            },
            final_txid: last.tx_meta >> 1,
            application_commits: 0,
            next_object_data_sequence: 1,
            next_undo_data_sequence: 0,
            resume: ControlResume::RetainedBoundary(ControlLogPosition {
                block: log,
                generation: region.block_meta(log).unwrap().generation,
                sequence: header.block_seq,
                entry: header.entry_count,
            }),
        });
    }
    let next = publish(&mut region, 3, payloads);
    install(&mut region, next);
    let state = region
        .streams
        .get(&(0x4000_0000 | GC_CARRIER_STREAM))
        .unwrap();
    assert_eq!(state.next_data_chunk_seq, 1);
    assert!(state.current_data_chunk_start.is_none());
    let cursor = region.stream_cursor(0x4000_0000 | GC_CARRIER_STREAM);
    let at = region.append_data_record(cursor, &bytes(false)).unwrap();
    assert_ne!(at.chunk_start_block, old);
    assert_eq!(
        region
            .data_chunk_header(at.chunk_start_block)
            .unwrap()
            .chunk_seq,
        1
    );
}

#[test]
fn append_policy_alias_revision_and_live_lease_blocks_genuinely_new_batch() {
    let (dir, mut region) = fresh();
    let payloads = values(&region, 2);
    let first = publish(&mut region, 2, payloads);
    install(&mut region, first.clone());
    let mut alias = FileBackedMemoryBlockRegion::open_for_test(&dir.path().join("policy")).unwrap();
    let slot = region.append_policy_slot().unwrap();
    assert!(Arc::ptr_eq(&slot, &alias.append_policy_slot().unwrap()));
    let lease = slot.acquire_writer(scope(&region)).unwrap();
    let payloads = values(&region, 3);
    let next = publish(&mut region, 3, payloads);
    let policy = region.prepare_append_policy(next, 0).unwrap();
    assert!(alias.install_append_policy(policy.clone()).is_err());
    let same = region.prepare_append_policy(first.clone(), 0);
    // The old observed snapshot cannot be silently reminted after publication.
    assert!(same.is_err());
    lease.validate().unwrap();
    drop(lease);
    let revision = region.install_append_policy(policy).unwrap();
    assert_eq!(revision.batch.unwrap().serial, 3);
    let cursor = alias.stream_cursor(0x4000_0000 | 7);
    assert!(
        alias
            .append_data_record_requires_allocation(cursor, &bytes(false))
            .unwrap()
    );
    assert!(alias.append_data_record(cursor, &bytes(false)).is_err());
    alias.refresh_from_image().unwrap();
    alias.append_data_record(cursor, &bytes(false)).unwrap();
}

#[test]
fn append_policy_same_batch_install_retains_original_bundle_and_revision() {
    let (_dir, mut region) = fresh();
    let payloads = values(&region, 2);
    let selected = publish(&mut region, 2, payloads);
    let policy = region.prepare_append_policy(selected.clone(), 0).unwrap();
    let revision = region.install_append_policy(policy.clone()).unwrap();
    let slot = region.append_policy_slot().unwrap();
    let lease = slot.acquire_writer(scope(&region)).unwrap();
    assert_eq!(region.install_append_policy(policy).unwrap(), revision);
    assert!(core::ptr::eq(lease.selected().unwrap(), selected.as_ref()));
}

#[test]
fn append_policy_unsealed_negative_cache_invalidated_across_aliases() {
    let (dir, mut region) = fresh();
    let alias = FileBackedMemoryBlockRegion::open_for_test(&dir.path().join("policy")).unwrap();
    let slot = region.append_policy_slot().unwrap();
    assert!(slot.lock().unwrap().unsealed_verified);
    let payloads = values(&region, 2);
    let _selected = publish(&mut region, 2, payloads);
    assert!(!slot.lock().unwrap().unsealed_verified);
    assert!(alias.append_policy_slot().is_err());
    let cursor = region.stream_cursor(0x4000_0000 | 7);
    assert!(region.append_data_record(cursor, &bytes(false)).is_err());
}

#[test]
fn append_policy_quarantine_not_cleared_by_refresh_drop_or_same_batch() {
    let (_dir, mut region) = fresh();
    let payloads = values(&region, 2);
    let selected = publish(&mut region, 2, payloads);
    let policy = region.prepare_append_policy(selected, 0).unwrap();
    region.install_append_policy(policy.clone()).unwrap();
    region.refresh_from_image().unwrap();
    let slot = region.append_policy_slot().unwrap();
    let lease = slot.acquire_writer(scope(&region)).unwrap();
    lease.mark_recovery_required().unwrap();
    drop(lease);
    assert!(region.refresh_from_image().is_err());
    assert!(region.install_append_policy(policy).is_err());
    assert!(slot.acquire_writer(scope(&region)).is_err());
}

#[test]
fn append_policy_wrong_role_refuses_before_any_image_write() {
    let (_dir, mut region) = fresh();
    let payloads = values(&region, 2);
    let selected = publish(&mut region, 2, payloads);
    install(&mut region, selected);
    let before = region.read(0, region.view().bytes_len()).unwrap();
    let data = region.stream_cursor(7);
    assert!(region.append_data_record(data, &bytes(false)).is_err());
    let data = region.stream_cursor(IMAGE | 7);
    assert!(region.append_data_record(data, &bytes(false)).is_err());
    let log = region.stream_cursor(0x4000_0000 | 7);
    let mut entry = TxLogEntry::new(0, 1, 3, 0, 0);
    entry.seal_crc32();
    assert!(region.append_log_entry(log, entry).is_err());
    assert!(region.alloc_log_block(0x4000_0000 | 7, 0).is_err());
    assert_eq!(region.read(0, region.view().bytes_len()).unwrap(), before);
}

#[test]
fn append_policy_role_floors_exclude_genesis_and_maintenance_old_tails() {
    let (_dir, mut region) = fresh();
    let mut old = Vec::new();
    for stream in [7, GC_CARRIER_STREAM] {
        for tag in [0x4000_0000, IMAGE] {
            let cursor = region.stream_cursor(tag | stream);
            let at = region
                .append_data_record(cursor, &bytes(tag == IMAGE))
                .unwrap();
            old.push((tag | stream, at.chunk_start_block));
        }
    }
    let mut payloads = values(&region, 2);
    if let ControlPayload::CaptureContract(contract) = &mut payloads[0] {
        for captured in &mut contract.streams {
            if [7, GC_CARRIER_STREAM].contains(&captured.stream) {
                if let CapturedStreamState::GenesisRetained {
                    next_object_data_sequence,
                    next_undo_data_sequence,
                    ..
                } = &mut captured.state
                {
                    *next_object_data_sequence = 1;
                    *next_undo_data_sequence = 1;
                }
            }
        }
    }
    let selected = publish(&mut region, 2, payloads);
    install(&mut region, selected);
    for (stream, old) in old {
        let cursor = region.stream_cursor(stream);
        let at = region
            .append_data_record(cursor, &bytes(stream & 0xc000_0000 == IMAGE))
            .unwrap();
        assert_ne!(at.chunk_start_block, old);
        assert_eq!(
            region
                .data_chunk_header(at.chunk_start_block)
                .unwrap()
                .chunk_seq,
            1
        );
    }
}

mod allocation_projection;

#[test]
fn append_policy_abandoned_prefix_physically_retires_then_refresh_stays_nonappendable() -> Result<()>
{
    let (_directory, mut region) = fresh();
    let cursor = region.stream_cursor(0x4000_0007);
    let location = region.append_data_record(cursor, &bytes(false))?;
    region.flush_data_chunk(location.chunk_start_block)?;
    region.fence()?;
    let mut entry = TxLogEntry::new(
        pack_object_granule_id(PackedGranuleDomain::TStruct, 41)?,
        1,
        3 << 1,
        location.data_block,
        location.data_offset,
    );
    entry.set_data_block_generation(region.block_meta(location.data_block)?.generation)?;
    entry.seal_crc32();
    let cursor = region.stream_cursor(7);
    let log = region.append_log_entry(cursor, entry)?;
    region.flush_log_block(log)?;
    region.fence()?;
    let inventory = PhysicalInventory::scan(&region.view(), 0)?;
    let observed = inventory.observe_capture_endpoint(&region.view(), 7, None)?;
    assert!(observed.last_committed.is_none());
    assert_eq!(observed.uncommitted_transactions, 1);
    let mut payloads = values(&region, 2);
    let ControlPayload::CaptureContract(contract) = &mut payloads[0] else {
        unreachable!()
    };
    contract
        .streams
        .iter_mut()
        .find(|s| s.stream == 7)
        .unwrap()
        .state = CapturedStreamState::Abandoned(AbandonedStream {
        endpoint: observed.endpoint,
        last_committed: None,
    });
    let selected = publish(&mut region, 2, payloads);
    install(&mut region, selected.clone());
    assert_eq!(region.streams[&7].current_log_block_start, None);
    for (block, kind, owner) in [
        (log, BlockKind::Log, 7),
        (
            location.chunk_start_block,
            BlockKind::ObjectData,
            0x4000_0007,
        ),
    ] {
        let meta = region.current_block_meta(block)?;
        let key = crate::runtime::transaction::SourceKey {
            incarnation_high: scope(&region).incarnation_high,
            incarnation_low: scope(&region).incarnation_low,
            region: 0,
            chunk: block,
            span_blocks: meta.chunk_blocks,
            generation: meta.generation,
        };
        assert!(PersistentGcRegion::retire_control_extent(
            &mut region,
            key,
            kind,
            owner
        )?);
    }
    region.refresh_from_image()?;
    assert_eq!(region.streams[&7].next_log_block_seq, 1);
    assert_eq!(region.streams[&7].current_log_block_start, None);
    assert_eq!(region.streams[&0x4000_0007].current_data_chunk_start, None);
    let _run = io_measurement::begin();
    assert!(region.alloc_log_block(7, 1).is_err());
    let cursor = region.stream_cursor(0x4000_0007);
    assert!(region.append_data_record(cursor, &bytes(false)).is_err());
    let observed = io_measurement::snapshot();
    assert_eq!(observed.write_attempted_calls, 0);
    assert_eq!(observed.flush_attempted_calls, 0);
    assert_eq!(observed.fence_data_attempted_calls, 0);
    Ok(())
}
