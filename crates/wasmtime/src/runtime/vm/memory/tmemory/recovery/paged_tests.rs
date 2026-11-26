use super::super::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};
use super::super::durable_log::StorageIncarnation;
use super::committed_scan::*;
use super::winner_index::*;
use super::*;
use crate::runtime::transaction::{
    GcCopyCertificate, GcObjectRecordRef, GcPublicationOrigin, PAGED_GC_STREAM,
    read_gc_record_in_view,
};

const INCARNATION: StorageIncarnation = StorageIncarnation { high: 1, low: 2 };

#[test]
fn closed_cut_covers_closing_entry_not_first_tail_or_later_block() {
    use super::closed_cuts::ClosedLogPosition;
    let cut = ClosedLogPosition {
        incarnation_high: 1,
        incarnation_low: 2,
        region: 0,
        stream: 7,
        log_block: 20,
        log_generation: 3,
        block_sequence: 4,
        next_entry: 8,
        final_txid: 9,
    };
    let mut position = cut.replay_position();
    position.entry = 7;
    assert!(cut.covers_entry(position, 0).unwrap());
    position.entry = 8;
    assert!(!cut.covers_entry(position, 0).unwrap());
    position.block = 2;
    position.sequence = 5;
    position.entry = 0;
    assert!(!cut.covers_entry(position, 0).unwrap());
    position.block = 99;
    position.sequence = 3;
    position.entry = 500;
    assert!(cut.covers_entry(position, 0).unwrap());
    position.sequence = 4;
    assert!(cut.covers_entry(position, 0).is_err());
    assert_eq!(ClosedLogPosition::decode(&cut.encode()).unwrap(), cut);
}

#[test]
fn closed_cut_capture_refuses_pending_then_accepts_late_commit() {
    use super::closed_cuts::ClosedCutCaptureCursor;
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("late-cut"), 32)
            .unwrap();
    let block = region.alloc_log_block(7, 0).unwrap();
    write_persistent_entries(&mut region, block, &[entry(1, 2, true), entry(2, 3, false)]);
    let index = stream(vec![block]);
    let mut capture =
        ClosedCutCaptureCursor::new(region.view().storage_incarnation().unwrap(), 0, 7);
    loop {
        let progress = capture.step(&region.view(), &index, 1).unwrap();
        if progress.status == ScanStatus::AwaitingCommit {
            break;
        }
        assert_eq!(progress.status, ScanStatus::More);
    }
    assert!(capture.closed_position().is_err());
    write_persistent_entries(&mut region, block, &[entry(1, 2, true), entry(2, 3, true)]);
    loop {
        if capture.step(&region.view(), &index, 1).unwrap().status == ScanStatus::Exhausted {
            break;
        }
    }
    let cut = capture.closed_position().unwrap().unwrap();
    assert_eq!((cut.next_entry, cut.final_txid), (2, 3));
    cut.validate(&region.view(), 0).unwrap();
}

fn entry(id: u64, txid: u32, committed: bool) -> TxLogEntry {
    let mut entry = TxLogEntry::new(id, 1, (txid << 1) | u32::from(committed), 0, 0);
    entry.seal_crc32();
    entry
}

fn encode(entry: TxLogEntry) -> [u8; 32] {
    let mut bytes = [0; 32];
    bytes[..8].copy_from_slice(&entry.logical_id.to_le_bytes());
    for (i, field) in [
        entry.version,
        entry.tx_meta,
        entry.data_block,
        entry.data_offset,
        entry.crc32,
        entry.entry_meta,
    ]
    .into_iter()
    .enumerate()
    {
        bytes[8 + i * 4..12 + i * 4].copy_from_slice(&field.to_le_bytes());
    }
    bytes
}

fn write_entries(region: &mut VMemoryBlockRegion, block: u32, entries: &[TxLogEntry]) {
    let mut header = region.log_block_header(block).unwrap();
    header.entry_count = entries.len() as u32;
    let base = block as usize * BLOCK_SIZE;
    region.write(base, &header.as_bytes()).unwrap();
    for (i, entry) in entries.iter().enumerate() {
        region
            .write(base + size_of::<LogBlockHeader>() + 32 * i, &encode(*entry))
            .unwrap();
    }
}

fn write_persistent_entries(
    region: &mut FileBackedMemoryBlockRegion,
    block: u32,
    entries: &[TxLogEntry],
) {
    let mut header = region.view().log_block_header(block).unwrap();
    header.entry_count = entries.len() as u32;
    let base = block as usize * BLOCK_SIZE;
    region.write(base, &header.as_bytes()).unwrap();
    for (i, entry) in entries.iter().enumerate() {
        region
            .write(base + size_of::<LogBlockHeader>() + 32 * i, &encode(*entry))
            .unwrap();
    }
}

fn stream(blocks: Vec<u32>) -> RecoveredStream {
    RecoveredStream {
        stream_id: 7,
        log_blocks: blocks,
        data_chunks: vec![],
    }
}

#[test]
fn bounded_scan_rereads_large_transaction_before_emitting() {
    let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
    let block = region.alloc_log_block(7, 0).unwrap();
    let entries = (0..90).map(|id| entry(id, 4, id == 89)).collect::<Vec<_>>();
    write_entries(&mut region, block, &entries);
    let index = stream(vec![block]);
    let mut cursor = CommittedStreamCursor::new(INCARNATION, 7);
    for _ in 0..90 {
        let step = cursor
            .step(&region.view(), &index, 1, &mut |_| {
                panic!("premature event")
            })
            .unwrap();
        assert_eq!(step.operations, 1);
        assert!(cursor.safe_position().is_none());
    }
    let mut seen = Vec::new();
    let mut commits = 0;
    for _ in 0..200 {
        let step = cursor
            .step(&region.view(), &index, 1, &mut |event| {
                match event {
                    CommittedScanEvent::Entry { entry, .. } => seen.push(entry.logical_id),
                    CommittedScanEvent::Commit { txid, .. } => {
                        assert_eq!(txid, 4);
                        commits += 1;
                    }
                    _ => {}
                }
                Ok(())
            })
            .unwrap();
        if step.status == ScanStatus::Exhausted {
            break;
        }
    }
    assert_eq!(seen, (0..90).collect::<Vec<_>>());
    assert_eq!(commits, 1);
    assert_eq!(cursor.safe_position().unwrap().entry, 90);
}

#[test]
fn bounded_scan_preserves_origin_across_blocks_and_slice_sizes() {
    let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
    let first = region.alloc_log_block(7, 0).unwrap();
    let second = region.alloc_log_block(7, 1).unwrap();
    // Transaction 3 is abandoned. Transaction 4 crosses a block boundary;
    // transaction 5 repeats the logical ID but must have a distinct origin.
    write_entries(
        &mut region,
        first,
        &[entry(99, 3, false), entry(42, 4, false)],
    );
    write_entries(
        &mut region,
        second,
        &[entry(43, 4, true), entry(42, 5, true)],
    );
    let index = stream(vec![first, second]);
    let generation = region.view().block_meta(second).unwrap().generation;
    let mut expected = Vec::new();
    for budget in [1, 2, 7, 128] {
        let mut cursor = CommittedStreamCursor::new(INCARNATION, 7);
        let mut observed = Vec::new();
        loop {
            let progress = cursor
                .step(&region.view(), &index, budget, &mut |event| {
                    if let CommittedScanEvent::Entry {
                        entry, publication, ..
                    } = event
                    {
                        observed.push((entry.logical_id, publication));
                    }
                    Ok(())
                })
                .unwrap();
            if progress.status == ScanStatus::Exhausted {
                break;
            }
            assert_eq!(progress.status, ScanStatus::More);
        }
        assert_eq!(observed.len(), 3);
        assert_eq!(
            observed.iter().map(|v| v.0).collect::<Vec<_>>(),
            [42, 43, 42]
        );
        for (i, &(_, publication)) in observed.iter().enumerate() {
            assert_eq!(
                publication.final_lp,
                ReplayPosition {
                    incarnation: INCARNATION,
                    stream: 7,
                    block: second,
                    generation,
                    sequence: 1,
                    entry: u32::from(i == 2),
                }
            );
            assert_eq!(publication.txid, if i == 2 { 5 } else { 4 });
            assert_eq!(publication.ordinal, if i == 1 { 1 } else { 0 });
        }
        assert_ne!(observed[0].1, observed[2].1);
        if expected.is_empty() {
            expected = observed;
        } else {
            assert_eq!(observed, expected);
        }
    }
}

#[test]
fn bounded_scan_late_pending_commit_cannot_be_skipped() {
    let mut region = VMemoryBlockRegion::new_for_test(16).unwrap();
    let block = region.alloc_log_block(7, 0).unwrap();
    write_entries(&mut region, block, &[entry(1, 3, false)]);
    let index = stream(vec![block]);
    let mut cursor = CommittedStreamCursor::new(INCARNATION, 7);
    let result = cursor
        .step(&region.view(), &index, 8, &mut |_| {
            panic!("provisional event")
        })
        .unwrap();
    assert_eq!(result.status, ScanStatus::AwaitingCommit);
    assert!(cursor.safe_position().is_none());
    write_entries(&mut region, block, &[entry(1, 3, true)]);
    let mut count = 0;
    let result = cursor
        .step(&region.view(), &index, 8, &mut |event| {
            if matches!(event, CommittedScanEvent::Commit { .. }) {
                count += 1;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(result.status, ScanStatus::Exhausted);
    assert_eq!(count, 1);
    assert_eq!(cursor.safe_position().unwrap().entry, 1);
}

#[test]
fn bounded_scan_rejects_grouping_across_retired_gap() {
    let mut region = VMemoryBlockRegion::new_for_test(16).unwrap();
    let a = region.alloc_log_block(7, 0).unwrap();
    let b = region.alloc_log_block(7, 2).unwrap();
    write_entries(&mut region, a, &[entry(1, 3, false)]);
    write_entries(&mut region, b, &[entry(2, 3, true)]);
    let mut cursor = CommittedStreamCursor::new(INCARNATION, 7);
    let error = cursor
        .step(&region.view(), &stream(vec![a, b]), 16, &mut |_| {
            panic!("joined transactions across retired prefix")
        })
        .unwrap_err();
    assert!(error.to_string().contains("retired log gap"));
}

#[test]
fn bounded_scan_resume_validates_generation_and_accepts_anchored_nonzero_sequence() {
    let mut region = VMemoryBlockRegion::new_for_test(16).unwrap();
    let block = region.alloc_log_block(7, 8).unwrap();
    write_entries(&mut region, block, &[entry(1, 3, true)]);
    let index = stream(vec![block]);
    let boundary = ReplayPosition {
        incarnation: INCARNATION,
        stream: 7,
        block,
        generation: region.block_meta(block).unwrap().generation,
        sequence: 8,
        entry: 0,
    };
    let mut cursor = CommittedStreamCursor::from_boundary(INCARNATION, 7, 0, boundary).unwrap();
    let mut count = 0;
    cursor
        .step(&region.view(), &index, 8, &mut |event| {
            if matches!(event, CommittedScanEvent::Commit { .. }) {
                count += 1;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(count, 1);
    let bad = ReplayPosition {
        generation: boundary.generation + 1,
        ..boundary
    };
    assert!(
        CommittedStreamCursor::from_boundary(INCARNATION, 7, 0, bad)
            .unwrap()
            .step(&region.view(), &index, 8, &mut |_| Ok(()))
            .unwrap_err()
            .to_string()
            .contains("generation mismatch")
    );
    assert!(
        CommittedStreamCursor::new(INCARNATION, 7)
            .step(&region.view(), &index, 8, &mut |_| Ok(()))
            .is_err()
    );
}

#[test]
fn winner_pages_budget_and_retry_do_not_skip_keys() {
    struct Index;
    impl RecoveryWinnerIndex for Index {
        fn next_after(&self, after: Option<u64>) -> Result<Option<RecoveryWinner>> {
            Ok([2, 8, 100]
                .into_iter()
                .find(|id| after.is_none_or(|a| *id > a))
                .map(|logical_id| RecoveryWinner {
                    logical_id,
                    version: 1,
                    data_block: 0,
                    data_offset: 0,
                }))
        }
    }
    let mut cursor = WinnerPageCursor::default();
    let mut seen = Vec::new();
    assert!(
        !cursor
            .step(&Index, 1, &mut |winner| {
                seen.push(winner.logical_id);
                Ok(())
            })
            .unwrap()
    );
    assert!(cursor.step(&Index, 1, &mut |_| bail!("retry")).is_err());
    while !cursor
        .step(&Index, 1, &mut |winner| {
            seen.push(winner.logical_id);
            Ok(())
        })
        .unwrap()
    {}
    assert_eq!(seen, [2, 8, 100]);
}

fn append_pgc(
    region: &mut FileBackedMemoryBlockRegion,
    sequence: u64,
    payload: &[u8],
    logged: bool,
) -> (DataRecordLocation, u32) {
    let stream = region.stream_cursor(PAGED_GC_STREAM);
    let record = RecoveredGcRecord {
        stream_id: PAGED_GC_STREAM,
        txid: sequence as u32,
        epoch: 1,
        sequence,
        payload: payload.to_vec(),
    };
    let location = region
        .append_data_record(stream, &record.encode().unwrap())
        .unwrap();
    let mut entry = TxLogEntry::new(
        1,
        sequence as u32,
        ((sequence as u32) << 1) | 1,
        location.data_block,
        location.data_offset,
    );
    entry.set_role(TxLogEntryRole::Gc);
    entry
        .set_data_block_generation(
            region
                .view()
                .block_meta(location.data_block)
                .unwrap()
                .generation,
        )
        .unwrap();
    entry.seal_crc32();
    let log = if logged {
        region.append_log_entry(stream, entry).unwrap()
    } else {
        u32::MAX
    };
    (location, log)
}

#[test]
fn pgc_latest_manifest_ignores_unlogged_pages_and_superseded_payload_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("gc"), 64).unwrap();
    let (old, _) = append_pgc(&mut region, 1, b"GCM1old", true);
    append_pgc(&mut region, 2, b"GCP1unlogged", false);
    let (latest, _) = append_pgc(&mut region, 3, b"GCM1latest", true);
    // Corrupt only a superseded body, retaining fixed identity/header/trailer.
    region
        .write(
            old.data_block as usize * BLOCK_SIZE + old.data_offset as usize + 40,
            &[255],
        )
        .unwrap();
    let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_eq!(recovered.gc_manifest.unwrap().block, latest.data_block);
    assert_eq!(recovered.gc_manifest.unwrap().offset, latest.data_offset);
    assert!(recovered.gc_records.is_empty());
    assert!(recovered.application_frontier.is_empty());
    assert!(recovered.winners.is_empty());
}

#[test]
fn pgc_torn_latest_committed_manifest_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("gc"), 64).unwrap();
    append_pgc(&mut region, 1, b"GCM1old", true);
    let (latest, _) = append_pgc(&mut region, 2, b"GCM1new", true);
    region
        .write(
            latest.data_block as usize * BLOCK_SIZE + latest.data_offset as usize + 40,
            &[255],
        )
        .unwrap();
    let error = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap_err();
    assert!(error.to_string().contains("checksum mismatch"));
}

#[test]
fn pgc_empty_stream_and_staged_pages_have_no_authority_and_keep_application_state() {
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("gc"), 32).unwrap();
    let logical_id = (PackedGranuleDomain::TGlobal as u64) << 60;
    let bytes = TMemory::encode_publication_data_record(
        logical_id,
        1,
        PackedGranuleDomain::TGlobal as u16,
        0,
        &super::test_support::null_root(),
    )
    .unwrap();
    let application = region.stream_cursor(3);
    let location = region.append_data_record(application, &bytes).unwrap();
    let mut publication =
        TxLogEntry::new(logical_id, 1, 3, location.data_block, location.data_offset);
    publication
        .set_data_block_generation(
            region
                .view()
                .block_meta(location.data_block)
                .unwrap()
                .generation,
        )
        .unwrap();
    publication.seal_crc32();
    region.append_log_entry(application, publication).unwrap();
    region.alloc_log_block(PAGED_GC_STREAM, 0).unwrap();
    append_pgc(&mut region, 1, b"GCP1staged-before-publication", false);
    let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert!(recovered.gc_manifest.is_none());
    assert!(recovered.gc_records.is_empty());
    assert_eq!(recovered.application_frontier, BTreeMap::from([(3, 1)]));
    assert_eq!(recovered.winners.len(), 1);
    assert_eq!(recovered.winners[0].logical_id, logical_id);
    assert!(recovered.root_object_ids.is_empty());
}

#[test]
fn pgc_latest_after_retired_log_prefix_keeps_shared_page_address() {
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("gc"), 64).unwrap();
    let (shared, _) = append_pgc(&mut region, 1, b"GCP1shared", false);
    let (_, old_log) = append_pgc(&mut region, 2, b"GCM1old", true);
    // The real block size is 512 KiB, not 4 KiB. Fill its actual capacity so
    // retiring the prefix removes a physical block, rather than a few records.
    let capacity = ((BLOCK_SIZE - size_of::<LogBlockHeader>()) / size_of::<TxLogEntry>()) as u64;
    for seq in 3..=capacity + 1 {
        append_pgc(&mut region, seq, b"GCM1old", true);
    }
    let shared_address = [
        shared.data_block.to_le_bytes(),
        shared.data_offset.to_le_bytes(),
    ]
    .concat();
    let payload = [b"GCM1".as_slice(), &shared_address].concat();
    let latest_sequence = capacity + 2;
    let (_, last_log) = append_pgc(&mut region, latest_sequence, &payload, true);
    assert_ne!(old_log, last_log);
    assert_eq!(
        region.view().log_block_header(last_log).unwrap().block_seq,
        1
    );
    region.retire_chunk_for_gc(old_log, BlockKind::Log).unwrap();
    region.fence().unwrap();
    let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    let reference = recovered.gc_manifest.unwrap();
    assert_eq!(reference.sequence, latest_sequence);
    let bytes = read_gc_record_in_view(
        &region.view(),
        region.storage_incarnation().unwrap(),
        reference,
    )
    .unwrap();
    assert_eq!(&bytes[40..48], shared_address.as_slice());
    assert!(
        region
            .view()
            .block_meta(shared.data_block)
            .unwrap()
            .is_active_or_sealed()
            .unwrap()
    );
    assert_eq!(
        region
            .read(
                shared.data_block as usize * BLOCK_SIZE + shared.data_offset as usize + 36,
                10
            )
            .unwrap(),
        b"GCP1shared"
    );
}

#[test]
fn pgc_duplicate_manifest_identity_conflict_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("gc"), 64).unwrap();
    append_pgc(&mut region, 1, b"GCM1same", true);
    append_pgc(&mut region, 1, b"GCM1other", true);
    let error = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap_err();
    assert!(error.to_string().contains("conflicting duplicate"));
}

#[test]
fn resident_winner_builder_reduces_versions_and_exact_duplicates_in_logical_order() {
    use super::resident_winners::ResidentWinnerBuilder;
    let mut builder = ResidentWinnerBuilder::new();
    for version in 1..=3 {
        for logical_id in (0..70).rev() {
            let winner = RecoveryWinner {
                logical_id,
                version,
                data_block: version * 10,
                data_offset: logical_id as u32,
            };
            builder.push(winner).unwrap();
            if logical_id % 5 == 0 {
                builder.push(winner).unwrap();
            }
        }
    }
    let winners = builder.finish().unwrap();
    assert_eq!(winners.len(), 70);
    for (logical_id, winner) in winners.iter().enumerate() {
        assert_eq!(winner.logical_id, logical_id as u64);
        assert_eq!(winner.version, 3);
        assert_eq!(winner.data_block, 30);
        assert_eq!(winner.data_offset, logical_id as u32);
    }
    assert!(winners.iter().all(|winner| winner.logical_id != 100));
}

#[test]
fn resident_winner_builder_rejects_equal_version_conflicts_even_below_latest() {
    use super::resident_winners::ResidentWinnerBuilder;
    let older = RecoveryWinner {
        logical_id: 4,
        version: 1,
        data_block: 2,
        data_offset: 0,
    };
    let newer = RecoveryWinner {
        version: 2,
        data_block: 4,
        ..older
    };
    let conflict = RecoveryWinner {
        data_block: 3,
        ..older
    };
    for input in [[older, newer], [newer, older]] {
        let mut builder = ResidentWinnerBuilder::new();
        for winner in input {
            builder.push(winner).unwrap();
        }
        let error = builder.push(conflict).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("duplicate committed version 1 for logical id 4")
        );
        assert!(builder.push(newer).is_err());
        assert!(builder.finish().is_err());
    }
}

#[test]
fn resident_winner_builder_empty_input_is_empty() {
    use super::resident_winners::ResidentWinnerBuilder;
    let winners = ResidentWinnerBuilder::new().finish().unwrap();
    assert!(winners.is_empty());
    assert!(winners.first().is_none());
}

#[test]
fn production_recovery_resident_reduction_returns_only_current_winners() {
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("history"), 32).unwrap();
    let logical_id = (PackedGranuleDomain::TGlobal as u64) << 60;
    let stream = region.stream_cursor(3);
    for version in 1..=4200 {
        let bytes = TMemory::encode_publication_data_record(
            logical_id,
            version,
            PackedGranuleDomain::TGlobal as u16,
            0,
            &super::test_support::null_root(),
        )
        .unwrap();
        let location = region.append_data_record(stream, &bytes).unwrap();
        let mut entry = TxLogEntry::new(
            logical_id,
            version,
            (version << 1) | 1,
            location.data_block,
            location.data_offset,
        );
        entry
            .set_data_block_generation(
                region
                    .view()
                    .block_meta(location.data_block)
                    .unwrap()
                    .generation,
            )
            .unwrap();
        entry.seal_crc32();
        region.append_log_entry(stream, entry).unwrap();
    }
    let serial = recover_region_with_options(
        &region.view(),
        TypeLayoutRegistry::default(),
        RecoveryOptions {
            parallelism: RecoveryParallelism::Serial,
        },
    )
    .unwrap();
    let default = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_eq!(default.winners, serial.winners);
    assert_eq!(default.application_frontier, serial.application_frontier);
    assert_eq!(default.next_stream_id, serial.next_stream_id);
    assert_eq!(default.root_object_ids, serial.root_object_ids);
    assert_eq!(
        default.committed_object_floors().unwrap(),
        serial.committed_object_floors().unwrap()
    );
    assert_eq!(default.tmemory_size_winners, serial.tmemory_size_winners);
    assert_eq!(
        default.tmemory_undo_rollbacks,
        serial.tmemory_undo_rollbacks
    );
    for recovered in [&serial, &default] {
        assert_eq!(recovered.winners.len(), 1);
        assert_eq!(recovered.winners[0].logical_id, logical_id);
        assert_eq!(recovered.winners[0].version, 4200);
        assert_eq!(recovered.application_frontier, BTreeMap::from([(3, 4200)]));
        assert_eq!(recovered.next_stream_id, 4);
        assert_eq!(recovered.streams.len(), 1);
        assert_eq!(recovered.streams[0].stream_id, 3);
        assert!(recovered.root_object_ids.is_empty());
        assert!(
            recovered
                .materialize_reachable_objects()
                .unwrap()
                .is_empty()
        );
        assert!(recovered.tmemory_size_winners.is_empty());
        assert!(recovered.tmemory_undo_rollbacks.is_empty());
        assert!(recovered.gc_records.is_empty());
        assert!(recovered.gc_manifest.is_none());
    }
}

#[test]
fn redirected_destinations_do_not_hide_distinct_publication_origins() {
    use super::resident_winners::ResidentWinnerBuilder;
    let winner = RecoveryWinner {
        logical_id: 4,
        version: 7,
        data_block: 30,
        data_offset: 40,
    };
    for (block, offset) in [(30, 40), (10, 40), (30, 20)] {
        let mut builder = ResidentWinnerBuilder::new();
        builder.push_with_origin(winner, 10, 20).unwrap();
        builder.push_with_origin(winner, 10, 20).unwrap();
        let error = builder.push_with_origin(winner, block, offset).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("duplicate committed version 7 for logical id 4")
        );
        assert!(builder.finish().is_err());
    }
}

fn append_raw_object(
    region: &mut FileBackedMemoryBlockRegion,
    stream_id: u32,
    bytes: &[u8],
    logged: bool,
) -> crate::runtime::transaction::persist::GcObjectRecordRef {
    let stream = region.stream_cursor(stream_id);
    let location = region.append_data_record(stream, bytes).unwrap();
    let header = TxDataRecordHeader::from_bytes(&bytes[..24]).unwrap();
    let (_, object) = unpack_object_granule_id(header.logical_id).unwrap();
    let meta = region.view().block_meta(location.data_block).unwrap();
    let incarnation = region.storage_incarnation().unwrap();
    if logged {
        let mut entry = TxLogEntry::new(
            header.logical_id,
            header.version,
            3,
            location.data_block,
            location.data_offset,
        );
        entry.set_data_block_generation(meta.generation).unwrap();
        entry.seal_crc32();
        region.append_log_entry(stream, entry).unwrap();
    }
    crate::runtime::transaction::persist::GcObjectRecordRef {
        incarnation_high: incarnation.high,
        incarnation_low: incarnation.low,
        region: 0,
        chunk: location.chunk_start_block,
        block: location.data_block,
        generation: meta.generation,
        offset: location.data_offset,
        len: bytes.len() as u32,
        object,
        version: header.version,
        layout: header.type_info,
        checksum: crate::runtime::transaction::persist::gc_record_checksum(bytes),
    }
}

fn raw_object_bytes() -> Vec<u8> {
    raw_object_bytes_for(41, 3)
}

fn raw_object_bytes_for(object: u64, version: u32) -> Vec<u8> {
    use crate::runtime::transaction::{ObjectPayload, ObjectValue, encode_object_record_for_test};
    let layout = TypeLayoutId::DEFAULT_STRUCT.get();
    let body = encode_object_record_for_test(
        object,
        version,
        layout,
        &ObjectPayload::Struct(vec![ObjectValue::I32(42)]),
    )
    .unwrap();
    let body = super::test_support::scalar_object_body(&body);
    TMemory::encode_publication_data_record(
        ((PackedGranuleDomain::TStruct as u64) << 60) | object,
        version,
        PackedGranuleDomain::TStruct as u16,
        layout,
        &body,
    )
    .unwrap()
}

fn ordinary_origin_for(
    region: &FileBackedMemoryBlockRegion,
    initial: GcObjectRecordRef,
) -> GcPublicationOrigin {
    let view = region.view();
    let mut streams = discover_streams(&view).unwrap();
    streams.retain(|stream| closed_cuts::is_application_log_stream(stream.stream_id));
    let origins = copy_origins::capture_copy_origins(&view, 0, &streams).unwrap();
    // These fixtures write and checksum raw_object_bytes(), whose body and
    // outer publication header are independently known to be TStruct.
    let origin = origins[&(initial.object, initial.version)]
        .bind(initial, PackedGranuleDomain::TStruct as u32)
        .unwrap();
    assert_eq!(origin.stream, 3);
    assert_eq!(origin.txid, 1);
    assert_eq!(origin.publication_ordinal, 0);
    origin
}

fn append_relocation(region: &mut FileBackedMemoryBlockRegion, decision: GcCopyCertificate) {
    use crate::runtime::transaction::GC_RELOCATION_STREAM;
    let stream = region.stream_cursor(GC_RELOCATION_STREAM);
    let txid = u32::try_from(decision.serial).unwrap();
    assert!(txid <= u32::MAX >> 1);
    let record = RecoveredGcRecord {
        stream_id: GC_RELOCATION_STREAM,
        txid,
        epoch: decision.epoch,
        sequence: decision.serial,
        payload: decision.encode().unwrap().to_vec(),
    };
    let location = region
        .append_data_record(stream, &record.encode().unwrap())
        .unwrap();
    let mut entry = TxLogEntry::new(
        decision.epoch,
        txid,
        (txid << 1) | 1,
        location.data_block,
        location.data_offset,
    );
    entry.set_role(TxLogEntryRole::Gc);
    entry
        .set_data_block_generation(
            region
                .view()
                .block_meta(location.data_block)
                .unwrap()
                .generation,
        )
        .unwrap();
    entry.seal_crc32();
    region.append_log_entry(stream, entry).unwrap();
}

/// Test-only physical writer uses the production directory/cut tree codecs.
/// Publication is explicit; staged pages alone never create log entries.
#[test]
fn recovery_rejects_removed_directory_stream_without_fallback() {
    for logged in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut region = FileBackedMemoryBlockRegion::create_for_test(
            &dir.path().join("unsupported-directory"),
            32,
        )
        .unwrap();
        let source = append_raw_object(&mut region, 0x1fff_fffa, &raw_object_bytes(), logged);
        // The helper uses an untagged stream. Old directory metadata used the
        // ObjectData stream tag, including when no log LP had been appended.
        let mut header = region.view().data_chunk_header(source.chunk).unwrap();
        header.stream_id = 0x5fff_fffa;
        region
            .write(source.chunk as usize * BLOCK_SIZE, &header.as_bytes())
            .unwrap();
        let discovered = discover_region(&region.view()).unwrap();
        assert!(
            discovered
                .streams
                .iter()
                .any(|stream| stream.stream_id == 0x5fff_fffa)
        );
        if !logged {
            assert!(
                discovered
                    .streams
                    .iter()
                    .all(|stream| stream.log_blocks.is_empty())
            );
        }
        let error = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("unsupported durable object-directory storage format")
        );
    }
}

#[test]
fn recovery_rejects_previous_region_format_even_without_directory_records() {
    let dir = tempfile::tempdir().unwrap();
    for magic in [0x5452_4547u32, 0x5452_4732u32] {
        let path = dir.path().join(format!("old-region-format-{magic:08x}"));
        let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
        region.write(0, &magic.to_le_bytes()).unwrap();
        region.flush(0, 4).unwrap();
        region.fence().unwrap();
        drop(region);
        assert!(
            FileBackedMemoryBlockRegion::open_for_test(&path).is_err(),
            "accepted unsupported region magic {magic:08x}"
        );
    }
}

#[test]
fn relocation_table_chain_or_offset_exact_carry_after_origin_lp_retirement() {
    #[cfg(feature = "transaction-address-offset")]
    {
        use super::object_metadata::carried_tests::offset_cases::{Case, check};
        check(Case::RetiredOriginCarry);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("relocation");
    let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 64).unwrap();
    let bytes = raw_object_bytes();
    let original = append_raw_object(&mut region, 3, &bytes, true);
    let origin = ordinary_origin_for(&region, original);
    let intermediate = append_raw_object(&mut region, 11, &bytes, false);
    let replacement = append_raw_object(&mut region, 12, &bytes, false);
    assert_ne!(original.chunk, intermediate.chunk);
    assert_ne!(intermediate.chunk, replacement.chunk);
    append_relocation(
        &mut region,
        GcCopyCertificate {
            serial: 1,
            epoch: 1,
            predecessor_serial: 0,
            kind: PackedGranuleDomain::TStruct as u32,
            origin,
            expected: original,
            replacement: intermediate,
        },
    );
    let last = GcCopyCertificate {
        serial: 2,
        epoch: 1,
        predecessor_serial: 1,
        kind: PackedGranuleDomain::TStruct as u32,
        origin,
        expected: intermediate,
        replacement,
    };
    append_relocation(&mut region, last);
    append_relocation(&mut region, last); // Exact repeated commit is idempotent.
    for retired in [original, intermediate] {
        region
            .retire_chunk_for_gc(retired.chunk, BlockKind::ObjectData)
            .unwrap();
        // Invalid bytes ensure an accidental original/intermediate read fails.
        region
            .write(
                retired.block as usize * BLOCK_SIZE + retired.offset as usize,
                &[255; 24],
            )
            .unwrap();
    }
    // Actually reuse both physical extents with different, unpublished bodies
    // and newer generations. Neither the origin nor intermediate is readable
    // through its old identity, and high raw orphan versions are not winners.
    for (stream, retired, orphan_id) in [(16, original, 900), (17, intermediate, 901)] {
        let orphan = append_raw_object(
            &mut region,
            stream,
            &raw_object_bytes_for(orphan_id, 999),
            false,
        );
        assert_eq!(
            (orphan.chunk, orphan.block, orphan.offset),
            (retired.chunk, retired.block, retired.offset)
        );
        assert!(orphan.generation > retired.generation);
        assert_ne!(orphan.checksum, retired.checksum);
    }
    region.flush(0, region.view().bytes_len()).unwrap();
    region.fence().unwrap();
    drop(region);
    let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    // Storage-parser fixture: inspect the selected physical copy, independently
    // of root tracing (this raw record fixture publishes no layout or roots).
    let winners = recovered
        .materialize_objects_for_diagnostics(&region.view())
        .unwrap();
    assert_eq!(winners.len(), 1);
    let winner = &winners[0];
    assert_eq!((winner.object_id, winner.version), (41, 3));
    assert_eq!(
        (winner.data_block, winner.data_offset),
        (replacement.block, replacement.offset)
    );
    assert_eq!(recovered.application_frontier, BTreeMap::from([(3, 1)]));
    assert!(recovered.gc_records.is_empty());
}

#[test]
fn relocation_table_or_offset_rejects_stale_source_and_keeps_duplicate_policy() {
    #[cfg(feature = "transaction-address-offset")]
    {
        use super::object_metadata::carried_tests::offset_cases::{Case, check};
        check(Case::StaleExpectedAndDuplicate);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("relocation"), 64).unwrap();
    let bytes = raw_object_bytes();
    let original = append_raw_object(&mut region, 3, &bytes, true);
    let origin = ordinary_origin_for(&region, original);
    let intermediate = append_raw_object(&mut region, 11, &bytes, false);
    let replacement = append_raw_object(&mut region, 12, &bytes, false);
    append_relocation(
        &mut region,
        GcCopyCertificate {
            serial: 1,
            epoch: 1,
            predecessor_serial: 0,
            kind: PackedGranuleDomain::TStruct as u32,
            origin,
            expected: original,
            replacement: intermediate,
        },
    );
    let wrong = GcObjectRecordRef {
        offset: intermediate.offset + 8,
        ..intermediate
    };
    append_relocation(
        &mut region,
        GcCopyCertificate {
            serial: 2,
            epoch: 1,
            predecessor_serial: 1,
            kind: PackedGranuleDomain::TStruct as u32,
            origin,
            expected: wrong,
            replacement,
        },
    );
    assert!(
        recover_region(&region.view(), TypeLayoutRegistry::default())
            .unwrap_err()
            .to_string()
            .contains("GC copy predecessor belongs to a different origin, kind, or source")
    );
    // A raw equal-version publication at a different location remains a conflict.
    let mut ordinary =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("ordinary"), 64).unwrap();
    append_raw_object(&mut ordinary, 3, &bytes, true);
    append_raw_object(&mut ordinary, 4, &bytes, true);
    assert!(
        recover_region(&ordinary.view(), TypeLayoutRegistry::default())
            .unwrap_err()
            .to_string()
            .contains("distinct committed ordinary origins")
    );
}

#[test]
fn recovery_without_gc_rejects_identical_ordinary_entries_at_distinct_final_lps() {
    use crate::runtime::transaction::GC_RELOCATION_STREAM;
    let dir = tempfile::tempdir().unwrap();
    let mut region = FileBackedMemoryBlockRegion::create_for_test(
        &dir.path().join("identical-ordinary-lps"),
        32,
    )
    .unwrap();
    let bytes = raw_object_bytes();
    let source = append_raw_object(&mut region, 3, &bytes, true);
    let baseline = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    let winners = baseline
        .materialize_objects_for_diagnostics(&region.view())
        .unwrap();
    assert_eq!(winners.len(), 1);
    assert_eq!((winners[0].object_id, winners[0].version), (41, 3));
    let streams = discover_streams(&region.view()).unwrap();
    assert!(streams.iter().all(|s| s.stream_id != GC_RELOCATION_STREAM));
    let application = streams.iter().find(|s| s.stream_id == 3).unwrap();
    assert_eq!(application.log_blocks.len(), 1);
    let block = application.log_blocks[0];
    let original = region.view().log_block_entry(block, 0).unwrap();
    assert!(is_final_lp(original));
    // Reuse the exact valid source, txid, version, CRC and entry bits. The
    // second LP's position alone distinguishes the canonical publication.
    let stream = region.stream_cursor(3);
    assert_eq!(region.append_log_entry(stream, original).unwrap(), block);
    assert_eq!(
        region.view().log_block_header(block).unwrap().entry_count,
        2
    );
    assert_eq!(region.view().log_block_entry(block, 0).unwrap(), original);
    assert_eq!(region.view().log_block_entry(block, 1).unwrap(), original);
    assert_eq!(
        region
            .read(
                source.block as usize * BLOCK_SIZE + source.offset as usize,
                source.len as usize,
            )
            .unwrap(),
        bytes
    );
    assert!(
        discover_streams(&region.view())
            .unwrap()
            .iter()
            .all(|s| s.stream_id != GC_RELOCATION_STREAM)
    );
    let error = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("distinct committed ordinary origins"),
        "identical physical source bypassed ordinary-origin validation: {error:#}"
    );
}

#[test]
fn relocation_table_or_offset_rejects_forged_origin_and_kind_before_body_read() {
    #[cfg(feature = "transaction-address-offset")]
    {
        use super::object_metadata::carried_tests::offset_cases::{Case, check};
        check(Case::ForgedOriginBeforeBody);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    for forged in ["ordinal", "txid", "final-lp", "kind"] {
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&dir.path().join(forged), 64).unwrap();
        let bytes = raw_object_bytes();
        let original = append_raw_object(&mut region, 3, &bytes, true);
        let origin = ordinary_origin_for(&region, original);
        let replacement = append_raw_object(&mut region, 12, &bytes, false);
        let mut certificate = GcCopyCertificate {
            serial: 1,
            epoch: 1,
            predecessor_serial: 0,
            kind: PackedGranuleDomain::TStruct as u32,
            origin,
            expected: original,
            replacement,
        };
        match forged {
            "ordinal" => certificate.origin.publication_ordinal += 1,
            "txid" => certificate.origin.txid += 1,
            "final-lp" => certificate.origin.final_log_entry += 1,
            "kind" => certificate.kind = PackedGranuleDomain::TArray as u32,
            _ => unreachable!(),
        }
        // Both physical refs are real and unchanged. The forgery is canonical
        // transaction identity or body domain, not a different source address.
        certificate.validate().unwrap();
        append_relocation(&mut region, certificate);
        // A payload read would fail a different invariant. The exact diagnostic
        // below proves active recovery rejects the metadata join first.
        region
            .write(
                replacement.block as usize * BLOCK_SIZE + replacement.offset as usize,
                &[255; 24],
            )
            .unwrap();
        let error = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("GC certificate conflicts with retained ordinary origin"),
            "{forged} bypassed prejoin rejection: {error:#}"
        );
    }
}

#[test]
fn relocation_table_destination_or_offset_current_source_missing_is_corruption() {
    #[cfg(feature = "transaction-address-offset")]
    {
        use super::object_metadata::carried_tests::offset_cases::{Case, check};
        check(Case::MissingCurrentBody);
        return;
    }
    use crate::runtime::transaction::GC_COPY_STREAM;
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("missing"), 64).unwrap();
    let bytes = raw_object_bytes();
    let original = append_raw_object(&mut region, 3, &bytes, true);
    let origin = ordinary_origin_for(&region, original);
    let replacement = append_raw_object(&mut region, GC_COPY_STREAM, &bytes, false);
    append_relocation(
        &mut region,
        GcCopyCertificate {
            serial: 1,
            epoch: 1,
            predecessor_serial: 0,
            kind: PackedGranuleDomain::TStruct as u32,
            origin,
            expected: original,
            replacement,
        },
    );
    region
        .retire_chunk_for_gc(original.chunk, BlockKind::ObjectData)
        .unwrap();
    region
        .retire_chunk_for_gc(replacement.chunk, BlockKind::ObjectData)
        .unwrap();
    drop(region);
    super::super::block_region::publish_committed_global_object_root(
        &dir.path().join("missing"),
        20,
        41,
    )
    .unwrap();
    let region = FileBackedMemoryBlockRegion::open_for_test(&dir.path().join("missing")).unwrap();
    let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_eq!(recovered.root_object_ids, vec![41]);
    let error = recovered.materialize_reachable_objects().unwrap_err();
    assert!(
        format!("{error:#}").contains("GC object chunk generation or extent mismatch"),
        "{error:#}"
    );
}
