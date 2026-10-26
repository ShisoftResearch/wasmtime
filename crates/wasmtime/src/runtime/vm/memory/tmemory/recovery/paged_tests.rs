use super::super::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};
use super::super::durable_log::StorageIncarnation;
use super::committed_scan::*;
use super::winner_index::*;
use super::*;
use crate::runtime::transaction::{PAGED_GC_STREAM, read_gc_record_in_view};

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
        &0u64.to_le_bytes(),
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
fn external_winner_index_spills_merges_reduces_and_shares_without_full_vector() {
    use super::external_index::ExternalWinnerBuilder;
    let dir = tempfile::tempdir().unwrap();
    let mut builder = ExternalWinnerBuilder::new(dir.path(), 3).unwrap();
    // Far more candidates than the buffer, with older versions across runs.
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
    let mut merge = builder.finish().unwrap();
    let mut steps = 0;
    while !merge.step(1).unwrap() {
        steps += 1;
        assert!(steps < 10_000);
    }
    assert!(steps > 210);
    let index = merge.index().unwrap();
    assert_eq!(index.len(), 70);
    drop(merge);
    let clone = index.clone();
    assert!(Arc::ptr_eq(&index, &clone));
    for logical_id in 0..70 {
        let winner = clone.get(logical_id).unwrap().unwrap();
        assert_eq!(winner.version, 3);
        assert_eq!(winner.data_offset, logical_id as u32);
    }
    assert!(index.get(100).unwrap().is_none());
    let mut cursor = WinnerPageCursor::default();
    let mut count = 0;
    while !cursor
        .step(index.as_ref(), 7, &mut |winner| {
            assert_eq!(winner.logical_id, count);
            count += 1;
            Ok(())
        })
        .unwrap()
    {}
    assert_eq!(count, 70);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    drop(index);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    drop(clone);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn external_winner_index_rejects_conflicting_duplicates_across_runs() {
    use super::external_index::ExternalWinnerBuilder;
    let dir = tempfile::tempdir().unwrap();
    let mut builder = ExternalWinnerBuilder::new(dir.path(), 1).unwrap();
    for data_block in [2, 3] {
        builder
            .push(RecoveryWinner {
                logical_id: 4,
                version: 1,
                data_block,
                data_offset: 0,
            })
            .unwrap();
    }
    let mut merge = builder.finish().unwrap();
    let error = loop {
        match merge.step(1) {
            Ok(false) => {}
            Ok(true) => panic!("conflicting same-version publication accepted"),
            Err(error) => break error,
        }
    };
    assert!(error.to_string().contains("duplicate committed version"));
    assert!(merge.step(1).is_err());
    assert!(merge.index().is_none());
}

#[test]
fn external_winner_index_empty_input_is_empty_and_releases_scratch() {
    use super::external_index::ExternalWinnerBuilder;
    let dir = tempfile::tempdir().unwrap();
    let mut merge = ExternalWinnerBuilder::new(dir.path(), 1)
        .unwrap()
        .finish()
        .unwrap();
    while !merge.step(1).unwrap() {}
    let index = merge.index().unwrap();
    assert_eq!(index.len(), 0);
    assert!(index.get(0).unwrap().is_none());
    assert!(index.next_after(None).unwrap().is_none());
    drop(merge);
    drop(index);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn production_recovery_spills_history_and_returns_only_current_winners() {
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
            &0u64.to_le_bytes(),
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
    let discovered = discover_region(&region.view()).unwrap();
    let (replays, index) = replay_streams_into_index(
        &region.view(),
        &discovered.streams,
        &discovered.data_chunk_index,
        RecoveryOptions {
            parallelism: RecoveryParallelism::Serial,
        },
    )
    .unwrap();
    assert!(replays.value.iter().all(|replay| replay.winners.is_empty()));
    assert_eq!(index.len(), 1);
    assert_eq!(index.get(logical_id).unwrap().unwrap().version, 4200);
    let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_eq!(recovered.winners.len(), 1);
    assert_eq!(recovered.winners[0].version, 4200);
    assert_eq!(recovered.application_frontier, BTreeMap::from([(3, 4200)]));
}

#[test]
fn redirected_destinations_do_not_hide_distinct_publication_origins() {
    use super::external_index::ExternalWinnerBuilder;
    let dir = tempfile::tempdir().unwrap();
    let mut builder = ExternalWinnerBuilder::new(dir.path(), 1).unwrap();
    let winner = RecoveryWinner {
        logical_id: 4,
        version: 7,
        data_block: 30,
        data_offset: 40,
    };
    builder.push_with_origin(winner, 10, 20).unwrap();
    builder.push_with_origin(winner, 30, 40).unwrap();
    let mut merge = builder.finish().unwrap();
    let error = loop {
        match merge.step(1) {
            Ok(false) => {}
            Ok(true) => panic!("distinct origins collapsed"),
            Err(e) => break e,
        }
    };
    assert!(error.to_string().contains("duplicate committed version"));
}

fn append_raw_object(
    region: &mut FileBackedMemoryBlockRegion,
    stream_id: u32,
    bytes: &[u8],
    logged: bool,
) -> crate::runtime::transaction::GcObjectRecordRef {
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
    crate::runtime::transaction::GcObjectRecordRef {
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
        checksum: crc32fast::hash(bytes),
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
    TMemory::encode_publication_data_record(
        ((PackedGranuleDomain::TStruct as u64) << 60) | object,
        version,
        PackedGranuleDomain::TStruct as u16,
        layout,
        &body,
    )
    .unwrap()
}

fn append_relocation(
    region: &mut FileBackedMemoryBlockRegion,
    decision: crate::runtime::transaction::GcRelocationRecord,
    sequence: u64,
) {
    use crate::runtime::transaction::GC_RELOCATION_STREAM;
    let stream = region.stream_cursor(GC_RELOCATION_STREAM);
    let record = RecoveredGcRecord {
        stream_id: GC_RELOCATION_STREAM,
        txid: sequence as u32,
        epoch: 1,
        sequence,
        payload: decision.encode().unwrap().to_vec(),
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
    region.append_log_entry(stream, entry).unwrap();
}

/// Test-only physical writer uses the production directory/cut tree codecs.
/// Publication is explicit; staged pages alone never create log entries.
struct DirectoryTestStore<'a> {
    region: &'a mut FileBackedMemoryBlockRegion,
    generation: u64,
    sequence: u64,
}
impl DirectoryTestStore<'_> {
    fn append(&mut self, payload: &[u8], published: bool) -> Result<GcPageRef> {
        use crate::runtime::transaction::persist::GC_DIRECTORY_STREAM;
        self.sequence += 1;
        let mut envelope = if published {
            b"GCM1".to_vec()
        } else {
            b"GCP1".to_vec()
        };
        envelope.extend_from_slice(payload);
        let record = RecoveredGcRecord {
            stream_id: GC_DIRECTORY_STREAM,
            txid: self.sequence as u32,
            epoch: self.generation,
            sequence: self.sequence,
            payload: envelope,
        };
        let bytes = record.encode()?;
        let stream = self.region.stream_cursor(GC_DIRECTORY_STREAM);
        let location = self.region.append_data_record(stream, &bytes)?;
        let meta = self.region.view().block_meta(location.data_block)?;
        let incarnation = self.region.storage_incarnation()?;
        let reference = GcPageRef {
            incarnation_high: incarnation.high,
            incarnation_low: incarnation.low,
            region: 0,
            chunk: location.chunk_start_block,
            block: location.data_block,
            generation: meta.generation,
            offset: location.data_offset,
            len: bytes.len() as u32,
            stream: GC_DIRECTORY_STREAM,
            txid: self.sequence as u32,
            epoch: self.generation,
            sequence: self.sequence,
            checksum: u32::from_le_bytes(bytes[bytes.len() - 4..].try_into().unwrap()),
            kind: u32::from(published),
        };
        if published {
            let mut entry = TxLogEntry::new(
                self.generation,
                reference.txid,
                (reference.txid << 1) | 1,
                reference.block,
                reference.offset,
            );
            entry.set_role(TxLogEntryRole::Gc);
            entry.set_data_block_generation(reference.generation)?;
            entry.seal_crc32();
            self.region.append_log_entry(stream, entry)?;
            self.region.flush(0, self.region.view().bytes_len())?;
            self.region.fence()?;
        }
        Ok(reference)
    }
}
impl crate::runtime::transaction::durable_gc::page_store::GcPageStore for DirectoryTestStore<'_> {
    fn read_page(&mut self, reference: GcPageRef) -> Result<Vec<u8>> {
        crate::runtime::transaction::persist::GcPageReader::from_region_view(&self.region.view())?
            .read_page(reference)
    }
    fn append_page(&mut self, bytes: &[u8]) -> Result<GcPageRef> {
        self.append(bytes, false)
    }
    fn publish(&mut self, bytes: &[u8]) -> Result<GcPageRef> {
        self.append(bytes, true)
    }
}

fn checkpoint_directory(
    region: &mut FileBackedMemoryBlockRegion,
    entries: &[crate::runtime::transaction::GcObjectRecordRef],
    highwater: u64,
    generation: u64,
) -> GcPageRef {
    use crate::runtime::transaction::durable_gc::directory::{DirectoryBuilder, DirectoryEntry};
    use crate::runtime::transaction::durable_gc::page_store::GcPageStore;
    use crate::runtime::transaction::persist::{
        DirectoryCheckpointManifest, DirectoryCutBuilder, GcPageReader,
    };
    let incarnation = region.storage_incarnation().unwrap();
    let mut capture =
        super::closed_cuts::DirectoryCutsCaptureCursor::new(incarnation, 0, None).unwrap();
    let mut captured = Vec::new();
    while !capture
        .step(&region.view(), 1, &mut |cut| {
            captured.push(cut);
            Ok(())
        })
        .unwrap()
    {}
    let (count, crc) = capture.certified_app_cuts().unwrap();
    assert_eq!(count, captured.len() as u64);
    let mut hash = crc32fast::Hasher::new();
    for cut in &captured {
        hash.update(&cut.encode());
    }
    assert_eq!(crc, hash.finalize());
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let mut store = DirectoryTestStore {
        region,
        generation,
        sequence: generation * 100,
    };
    let mut directory = DirectoryBuilder::new();
    for entry in entries {
        let source = reader
            .describe_directory_source(
                crate::runtime::transaction::PersistentRecoveredRecordLocation {
                    object_id: crate::runtime::transaction::ObjectId {
                        object_index: entry.object,
                    },
                    version: entry.version,
                    data_block: entry.block,
                    data_offset: entry.offset,
                    record_len: u64::from(entry.len) - 24,
                },
            )
            .unwrap();
        directory
            .push(
                &mut store,
                DirectoryEntry {
                    directory_version: 7,
                    source,
                },
            )
            .unwrap();
    }
    let root = directory.finish(&mut store).unwrap();
    let mut cuts = DirectoryCutBuilder::new();
    for cut in captured {
        cuts.push(&mut store, cut).unwrap();
    }
    let cuts = cuts.finish(&mut store).unwrap();
    let manifest = DirectoryCheckpointManifest {
        incarnation_high: incarnation.high,
        incarnation_low: incarnation.low,
        generation,
        directory_root: root.root,
        directory_count: root.count,
        cuts_root: cuts.root,
        cuts_count: cuts.count,
        relocation_cut: capture.relocation_cut().unwrap(),
        allocation_frontier: highwater,
        directory_frontier: 100,
    };
    store.publish(&manifest.encode().unwrap()).unwrap()
}

#[test]
fn directory_base_tail_redirect_precedes_retired_original_and_intermediate_reads() {
    use crate::runtime::transaction::{GcRelocationRecord, ObjectId};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("directory-base");
    let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 64).unwrap();
    let bytes = raw_object_bytes();
    let original = append_raw_object(&mut region, 3, &bytes, true);
    checkpoint_directory(&mut region, &[original], 500, 1);
    let middle = append_raw_object(&mut region, 11, &bytes, false);
    let last = append_raw_object(&mut region, 12, &bytes, false);
    append_relocation(
        &mut region,
        GcRelocationRecord {
            expected: original,
            replacement: middle,
        },
        1,
    );
    append_relocation(
        &mut region,
        GcRelocationRecord {
            expected: middle,
            replacement: last,
        },
        2,
    );
    for retired in [original, middle] {
        region
            .retire_chunk_for_gc(retired.chunk, BlockKind::ObjectData)
            .unwrap();
        region
            .write(
                retired.block as usize * BLOCK_SIZE + retired.offset as usize,
                &[255; 56],
            )
            .unwrap();
    }
    region.flush(0, region.view().bytes_len()).unwrap();
    region.fence().unwrap();
    drop(region);
    let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert!(recovered.object_winners.is_empty());
    assert!(recovered.winners.is_empty());
    assert_eq!(recovered.application_frontier[&3], 1);
    assert_eq!(recovered.directory_allocation_frontier, 500);
    let entry = recovered
        .object_directory
        .unwrap()
        .get(ObjectId { object_index: 41 })
        .unwrap()
        .unwrap();
    assert_eq!(entry.directory_version, 7);
    let location = entry.record_source.unwrap().location;
    assert_eq!(location.data_block, last.block);
    assert_eq!(
        location.data_record_offset,
        u64::from(last.block) * BLOCK_SIZE as u64 + u64::from(last.offset)
    );
}

#[test]
fn directory_empty_base_skips_covered_corrupt_object_and_replays_new_stream() {
    use crate::runtime::transaction::ObjectId;
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("empty-directory"), 64)
            .unwrap();
    let original = append_raw_object(&mut region, 3, &raw_object_bytes(), true);
    checkpoint_directory(&mut region, &[], 500, 1);
    region
        .retire_chunk_for_gc(original.chunk, BlockKind::ObjectData)
        .unwrap();
    region
        .write(
            original.block as usize * BLOCK_SIZE + original.offset as usize,
            &[255; 56],
        )
        .unwrap();
    let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert!(
        recovered
            .object_directory
            .unwrap()
            .next_after(None)
            .unwrap()
            .is_none()
    );
    assert_eq!(recovered.directory_allocation_frontier, 500);
    append_raw_object(&mut region, 9, &raw_object_bytes_for(501, 1), true);
    let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert!(
        recovered
            .object_directory
            .unwrap()
            .get(ObjectId { object_index: 501 })
            .unwrap()
            .is_some()
    );
    assert_eq!(recovered.directory_allocation_frontier, 502);
    assert_eq!(recovered.application_frontier[&3], 1);
    assert_eq!(recovered.application_frontier[&9], 1);
}

#[test]
fn directory_tail_conflicting_same_version_publication_is_not_a_relocation() {
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("duplicate-directory"), 64)
            .unwrap();
    let original = append_raw_object(&mut region, 3, &raw_object_bytes(), true);
    checkpoint_directory(&mut region, &[original], 500, 1);
    append_raw_object(&mut region, 9, &raw_object_bytes(), true);
    let error = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("duplicate committed object version"),
        "{error:#}"
    );
}

#[test]
fn directory_corrupt_latest_manifest_never_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("torn-directory"), 64)
            .unwrap();
    checkpoint_directory(&mut region, &[], 500, 1);
    let newest = checkpoint_directory(&mut region, &[], 900, 2);
    region
        .write(
            newest.block as usize * BLOCK_SIZE + newest.offset as usize + 45,
            &[255],
        )
        .unwrap();
    assert!(recover_region(&region.view(), TypeLayoutRegistry::default()).is_err());
}

#[test]
fn directory_latest_empty_checkpoint_replaces_nonempty_base_without_old_payload_read() {
    const APP_STREAM: u32 = 0x2000_0000;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("latest-empty-directory");
    let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 64).unwrap();
    let original = append_raw_object(&mut region, APP_STREAM, &raw_object_bytes(), true);
    checkpoint_directory(&mut region, &[original], 500, 1);
    checkpoint_directory(&mut region, &[], 500, 2);
    region
        .retire_chunk_for_gc(original.chunk, BlockKind::ObjectData)
        .unwrap();
    region
        .write(
            original.block as usize * BLOCK_SIZE + original.offset as usize,
            &[255; 56],
        )
        .unwrap();
    region.flush(0, region.view().bytes_len()).unwrap();
    region.fence().unwrap();
    drop(region);
    let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_eq!(recovered.directory_checkpoint.unwrap().generation, 2);
    assert_eq!(recovered.directory_checkpoint.unwrap().directory_count, 0);
    assert_eq!(recovered.directory_checkpoint.unwrap().cuts_count, 1);
    assert!(
        recovered
            .object_directory
            .unwrap()
            .next_after(None)
            .unwrap()
            .is_none()
    );
    assert_eq!(recovered.application_frontier[&APP_STREAM], 1);
    assert_eq!(recovered.directory_allocation_frontier, 500);
}

#[test]
fn directory_covered_mixed_transaction_keeps_root_and_commit_count() {
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("mixed-directory"), 64)
            .unwrap();
    let original = append_raw_object(&mut region, 3, &raw_object_bytes(), true);
    let found = discover_region(&region.view()).unwrap();
    let log = found
        .streams
        .iter()
        .find(|s| s.stream_id == 3)
        .unwrap()
        .log_blocks[0];
    let mut object_lp = region.view().log_block_entry(log, 0).unwrap();
    object_lp.tx_meta = 2; // Same txid1; root below closes this transaction.
    object_lp.seal_crc32();
    region
        .write(
            log as usize * BLOCK_SIZE + size_of::<LogBlockHeader>(),
            &encode(object_lp),
        )
        .unwrap();
    let root_id = ((PackedGranuleDomain::TGlobal as u64) << 60) | 1;
    let root_bytes = TMemory::encode_publication_data_record(
        root_id,
        1,
        PackedGranuleDomain::TGlobal as u16,
        0,
        &0u64.to_le_bytes(),
    )
    .unwrap();
    let root_stream = region.stream_cursor(4);
    let root = region.append_data_record(root_stream, &root_bytes).unwrap();
    let mut root_lp = TxLogEntry::new(root_id, 1, 3, root.data_block, root.data_offset);
    root_lp
        .set_data_block_generation(
            region
                .view()
                .block_meta(root.data_block)
                .unwrap()
                .generation,
        )
        .unwrap();
    root_lp.seal_crc32();
    let app_stream = region.stream_cursor(3);
    region.append_log_entry(app_stream, root_lp).unwrap();
    checkpoint_directory(&mut region, &[], 500, 1);
    region
        .retire_chunk_for_gc(original.chunk, BlockKind::ObjectData)
        .unwrap();
    region
        .write(
            original.block as usize * BLOCK_SIZE + original.offset as usize,
            &[255; 56],
        )
        .unwrap();
    let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_eq!(recovered.application_frontier[&3], 1);
    assert_eq!(recovered.winners.len(), 1);
    assert_eq!(recovered.winners[0].logical_id, root_id);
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
fn directory_global_cut_capture_poisoned_on_unresolved_stream() {
    use super::closed_cuts::DirectoryCutsCaptureCursor;
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("global-cut"), 32)
            .unwrap();
    let first = region.alloc_log_block(3, 0).unwrap();
    let second = region.alloc_log_block(9, 0).unwrap();
    write_persistent_entries(&mut region, first, &[entry(1, 1, true)]);
    write_persistent_entries(&mut region, second, &[entry(2, 2, false)]);
    let mut cursor =
        DirectoryCutsCaptureCursor::new(region.view().storage_incarnation().unwrap(), 0, None)
            .unwrap();
    let mut emitted = Vec::new();
    let error = loop {
        match cursor.step(&region.view(), 1, &mut |cut| {
            emitted.push(cut);
            Ok(())
        }) {
            Ok(false) => {}
            Ok(true) => panic!("unresolved capture certified"),
            Err(e) => break e,
        }
    };
    assert!(error.to_string().contains("unresolved pending transaction"));
    assert_eq!(emitted.len(), 1);
    assert!(cursor.certified_app_cuts().is_err());
    assert!(cursor.relocation_cut().is_err());
    assert!(cursor.step(&region.view(), 1, &mut |_| Ok(())).is_err());
}

#[test]
fn directory_cut_capture_includes_full_application_namespace_excludes_exact_maintenance() {
    use crate::runtime::transaction::persist::{
        GC_DIRECTORY_STREAM, is_directory_application_stream,
    };
    use crate::runtime::transaction::{GC_COPY_STREAM, GC_RELOCATION_STREAM, PAGED_GC_STREAM};
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("all-streams"), 64)
            .unwrap();
    let applications = [7, 0x2000_0000, 0x3fff_ffff];
    for stream in applications {
        assert!(is_directory_application_stream(stream));
        let block = region.alloc_log_block(stream, 0).unwrap();
        write_persistent_entries(&mut region, block, &[entry(1, 1, true)]);
    }
    for stream in [
        GC_DIRECTORY_STREAM,
        GC_COPY_STREAM,
        GC_RELOCATION_STREAM,
        PAGED_GC_STREAM,
        0x1fff_fffe,
    ] {
        assert!(!is_directory_application_stream(stream));
        region.alloc_log_block(stream, 0).unwrap();
    }
    assert!(!is_directory_application_stream(0x4000_0000));
    let mut capture = super::closed_cuts::DirectoryCutsCaptureCursor::new(
        region.storage_incarnation().unwrap(),
        0,
        None,
    )
    .unwrap();
    let mut cuts = Vec::new();
    while !capture
        .step(&region.view(), 1, &mut |cut| {
            cuts.push(cut);
            Ok(())
        })
        .unwrap()
    {}
    assert_eq!(
        cuts.iter().map(|cut| cut.stream).collect::<Vec<_>>(),
        applications
    );
    assert_eq!(capture.certified_app_cuts().unwrap().0, 3);
    assert!(capture.relocation_cut().unwrap().is_none());
}

#[test]
fn relocation_chain_recovers_before_reading_retired_original_or_intermediate() {
    use crate::runtime::transaction::GcRelocationRecord;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("relocation");
    let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 64).unwrap();
    let bytes = raw_object_bytes();
    let original = append_raw_object(&mut region, 3, &bytes, true);
    let intermediate = append_raw_object(&mut region, 11, &bytes, false);
    let replacement = append_raw_object(&mut region, 12, &bytes, false);
    assert_ne!(original.chunk, intermediate.chunk);
    assert_ne!(intermediate.chunk, replacement.chunk);
    append_relocation(
        &mut region,
        GcRelocationRecord {
            expected: original,
            replacement: intermediate,
        },
        1,
    );
    let last = GcRelocationRecord {
        expected: intermediate,
        replacement,
    };
    append_relocation(&mut region, last, 2);
    append_relocation(&mut region, last, 2); // Exact repeated commit is idempotent.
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
    region.flush(0, region.view().bytes_len()).unwrap();
    region.fence().unwrap();
    drop(region);
    let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_eq!(recovered.object_winners.len(), 1);
    let winner = &recovered.object_winners[0];
    assert_eq!((winner.object_id, winner.version), (41, 3));
    assert_eq!(
        (winner.data_block, winner.data_offset),
        (replacement.block, replacement.offset)
    );
    assert_eq!(recovered.application_frontier, BTreeMap::from([(3, 1)]));
    assert!(recovered.gc_records.is_empty());
}

#[test]
fn relocation_rejects_stale_expected_source_and_keeps_duplicate_policy() {
    use crate::runtime::transaction::GcRelocationRecord;
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("relocation"), 64).unwrap();
    let bytes = raw_object_bytes();
    let original = append_raw_object(&mut region, 3, &bytes, true);
    let replacement = append_raw_object(&mut region, 12, &bytes, false);
    let wrong = crate::runtime::transaction::GcObjectRecordRef {
        offset: original.offset + 8,
        ..original
    };
    append_relocation(
        &mut region,
        GcRelocationRecord {
            expected: wrong,
            replacement,
        },
        1,
    );
    assert!(
        recover_region(&region.view(), TypeLayoutRegistry::default())
            .unwrap_err()
            .to_string()
            .contains("no matching application publication")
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
            .contains("duplicate committed object version")
    );
}

#[test]
fn relocation_missing_final_destination_is_corruption_not_dead() {
    use crate::runtime::transaction::{GC_COPY_STREAM, GcRelocationRecord};
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("missing"), 64).unwrap();
    let bytes = raw_object_bytes();
    let original = append_raw_object(&mut region, 3, &bytes, true);
    let replacement = append_raw_object(&mut region, GC_COPY_STREAM, &bytes, false);
    append_relocation(
        &mut region,
        GcRelocationRecord {
            expected: original,
            replacement,
        },
        1,
    );
    region
        .retire_chunk_for_gc(original.chunk, BlockKind::ObjectData)
        .unwrap();
    region
        .retire_chunk_for_gc(replacement.chunk, BlockKind::ObjectData)
        .unwrap();
    let error = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("GC object chunk generation or extent mismatch")
    );
}
