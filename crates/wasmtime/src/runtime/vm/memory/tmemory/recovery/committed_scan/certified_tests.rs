//! Fixtures assume a semantically validated control authority. They test the
//! cursor boundary, not a control codec, writer completeness, or flush protocol.
use super::super::super::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};
use super::super::closed_cuts::ClosedLogPosition;
use super::*;

const STREAM: u32 = 7;

fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let dir = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("certified"), 32).unwrap();
    (dir, region)
}

fn entry(id: u64, tx: u32, final_lp: bool, role: TxLogEntryRole) -> TxLogEntry {
    let mut e = TxLogEntry::new(id, 1, (tx << 1) | u32::from(final_lp), 0, 0);
    e.set_role(role);
    e.seal_crc32();
    e
}

fn write_entries(region: &mut FileBackedMemoryBlockRegion, block: u32, entries: &[TxLogEntry]) {
    let mut h = region.view().log_block_header(block).unwrap();
    h.entry_count = entries.len() as u32;
    let base = block as usize * BLOCK_SIZE;
    region.write(base, &h.as_bytes()).unwrap();
    for (i, e) in entries.iter().enumerate() {
        let mut bytes = [0u8; 32];
        bytes[..8].copy_from_slice(&e.logical_id.to_le_bytes());
        for (j, v) in [
            e.version,
            e.tx_meta,
            e.data_block,
            e.data_offset,
            e.crc32,
            e.entry_meta,
        ]
        .into_iter()
        .enumerate()
        {
            bytes[8 + 4 * j..12 + 4 * j].copy_from_slice(&v.to_le_bytes());
        }
        region
            .write(base + size_of::<LogBlockHeader>() + 32 * i, &bytes)
            .unwrap();
    }
}

fn index(blocks: Vec<u32>) -> RecoveredStream {
    RecoveredStream {
        stream_id: STREAM,
        log_blocks: blocks,
        data_chunks: vec![],
    }
}

fn position(region: &FileBackedMemoryBlockRegion, block: u32, entry: u32) -> ReplayPosition {
    ReplayPosition {
        incarnation: region.view().storage_incarnation().unwrap(),
        stream: STREAM,
        block,
        generation: region.view().block_meta(block).unwrap().generation,
        sequence: region.view().log_block_header(block).unwrap().block_seq,
        entry,
    }
}

fn cut(region: &FileBackedMemoryBlockRegion, block: u32, next_entry: u32) -> ClosedLogPosition {
    let p = position(region, block, next_entry);
    ClosedLogPosition {
        incarnation_high: p.incarnation.high,
        incarnation_low: p.incarnation.low,
        region: 0,
        stream: STREAM,
        log_block: block,
        log_generation: p.generation,
        block_sequence: p.sequence,
        next_entry,
        final_txid: 3,
    }
}

fn grant(cut: ClosedLogPosition, resume: CertifiedResume) -> CertifiedStreamStart {
    CertifiedStreamStart::for_test(cut, 2, 21, resume).unwrap()
}

fn missing_cut(region: &FileBackedMemoryBlockRegion) -> ClosedLogPosition {
    let inc = region.view().storage_incarnation().unwrap();
    ClosedLogPosition {
        incarnation_high: inc.high,
        incarnation_low: inc.low,
        region: 0,
        stream: STREAM,
        log_block: u32::MAX,
        log_generation: 1,
        block_sequence: 8,
        next_entry: 1,
        final_txid: 3,
    }
}

fn finish(
    cursor: &mut CommittedStreamCursor,
    region: &FileBackedMemoryBlockRegion,
    idx: &dyn RecoveryLogIndex,
) -> (ScanStatus, Vec<CommittedScanEvent>) {
    let mut events = Vec::new();
    for _ in 0..128 {
        let p = cursor
            .step(&region.view(), idx, 1, &mut |e| {
                events.push(e);
                Ok(())
            })
            .unwrap();
        if p.status != ScanStatus::More {
            return (p.status, events);
        }
    }
    panic!("finite fixture did not terminate")
}

#[test]
fn certified_partial_block_preserves_whole_mixed_tail_without_reading_covered_lp() {
    let (_dir, mut r) = fixture();
    let b = r.alloc_log_block(STREAM, 8).unwrap();
    let mut covered = entry(1, 3, true, TxLogEntryRole::TObjectPub);
    covered.crc32 ^= 1; // Covered bytes must not be read, even while still stored.
    write_entries(
        &mut r,
        b,
        &[
            covered,
            entry(2, 4, false, TxLogEntryRole::TMemoryUndo),
            entry(3, 4, true, TxLogEntryRole::TObjectPub),
        ],
    );
    let closed = cut(&r, b, 1);
    assert!(closed.validate(&r.view(), 0).is_err());
    let idx = index(vec![b]);
    let start = grant(closed, CertifiedResume::RetainedBoundary);
    let observation = crate::runtime::transaction::recovery_measurement::begin();
    let mut c = CommittedStreamCursor::from_certified_start(&r.view(), 0, &idx, &start).unwrap();
    let (status, events) = finish(&mut c, &r, &idx);
    let sample = observation.finish();
    assert!(sample.valid);
    assert_eq!(sample.native.cursor_entry_visits, 4);
    assert_eq!(sample.native.unique_physical_entries, 2);
    assert_eq!(sample.native.repeated_physical_entry_visits, 2);
    assert_eq!(sample.native.cursor_application_commit_visits, 1);
    assert_eq!(sample.native.cursor_publication_visits, 1);
    assert_eq!(status, ScanStatus::Exhausted);
    let publications = events
        .iter()
        .filter_map(|e| match e {
            CommittedScanEvent::Entry {
                entry, publication, ..
            } => Some((entry.logical_id, publication.ordinal)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(publications, [(2, 0), (3, 1)]);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, CommittedScanEvent::Commit { .. }))
            .count(),
        1
    );
    assert_eq!(c.safe_position().unwrap().entry, 3);
}

#[test]
fn certified_initial_generation_zero_is_valid_and_not_a_wildcard() {
    let (_dir, mut r) = fixture();
    let old = r.alloc_log_block(STREAM, 8).unwrap();
    let tail = r.alloc_log_block(STREAM, 9).unwrap();
    write_entries(
        &mut r,
        old,
        &[entry(1, 3, true, TxLogEntryRole::TObjectPub)],
    );
    write_entries(
        &mut r,
        tail,
        &[entry(2, 4, true, TxLogEntryRole::TObjectPub)],
    );
    let closed = cut(&r, old, 1);
    let first = position(&r, tail, 0);
    // Use the allocator's actual initial generation, without bumping fixtures.
    assert_eq!(closed.log_generation, 0);
    assert_eq!(first.generation, 0);
    let idx = index(vec![old, tail]);
    for resume in [
        CertifiedResume::RetainedBoundary,
        CertifiedResume::RequiredTail(first),
    ] {
        let start = grant(closed, resume);
        let mut cursor =
            CommittedStreamCursor::from_certified_start(&r.view(), 0, &idx, &start).unwrap();
        let (status, events) = finish(&mut cursor, &r, &idx);
        assert_eq!(status, ScanStatus::Exhausted);
        assert!(
            events
                .iter()
                .any(|e| matches!(e,CommittedScanEvent::Entry{entry,..} if entry.logical_id==2))
        );
    }
    let wrong_cut = ClosedLogPosition {
        log_generation: 1,
        ..closed
    };
    let start = grant(wrong_cut, CertifiedResume::RetainedBoundary);
    assert!(CommittedStreamCursor::from_certified_start(&r.view(), 0, &idx, &start).is_err());
    let wrong_tail = ReplayPosition {
        generation: 1,
        ..first
    };
    let start = grant(closed, CertifiedResume::RequiredTail(wrong_tail));
    assert!(CommittedStreamCursor::from_certified_start(&r.view(), 0, &idx, &start).is_err());
}

#[test]
fn certified_required_successor_survives_real_closing_block_retirement() {
    let (_dir, mut r) = fixture();
    let old = r.alloc_log_block(STREAM, 8).unwrap();
    write_entries(
        &mut r,
        old,
        &[entry(1, 3, true, TxLogEntryRole::TObjectPub)],
    );
    let closed = cut(&r, old, 1);
    let tail = r.alloc_log_block(STREAM, 9).unwrap();
    write_entries(
        &mut r,
        tail,
        &[entry(2, 4, true, TxLogEntryRole::TObjectPub)],
    );
    let start = grant(closed, CertifiedResume::RequiredTail(position(&r, tail, 0)));
    assert!(
        r.gc_retire_generation(old, closed.log_generation, true)
            .unwrap()
    );
    r.write(old as usize * BLOCK_SIZE, &[0u8; 32]).unwrap();
    assert!(closed.validate(&r.view(), 0).is_err());
    let idx = index(vec![tail]);
    let mut c = CommittedStreamCursor::from_certified_start(&r.view(), 0, &idx, &start).unwrap();
    let (status, events) = finish(&mut c, &r, &idx);
    assert_eq!(status, ScanStatus::Exhausted);
    assert!(
        events
            .iter()
            .any(|e| matches!(e,CommittedScanEvent::Entry{entry,..} if entry.logical_id==2))
    );
}

#[test]
fn certified_missing_required_tail_never_means_empty() {
    let (_dir, mut r) = fixture();
    let tail = r.alloc_log_block(STREAM, 9).unwrap();
    for start in [
        grant(
            missing_cut(&r),
            CertifiedResume::RequiredTail(position(&r, tail, 0)),
        ),
        grant(cut(&r, tail, 1), CertifiedResume::RetainedBoundary),
    ] {
        assert!(
            CommittedStreamCursor::from_certified_start(&r.view(), 0, &index(vec![]), &start)
                .is_err()
        );
    }
}

#[test]
fn certified_empty_required_anchor_is_still_required_before_first_step() {
    let (_dir, mut r) = fixture();
    let b = r.alloc_log_block(STREAM, 9).unwrap();
    let start = grant(
        missing_cut(&r),
        CertifiedResume::RequiredTail(position(&r, b, 0)),
    );
    let idx = index(vec![b]);
    let mut c = CommittedStreamCursor::from_certified_start(&r.view(), 0, &idx, &start).unwrap();
    assert!(
        c.step(&r.view(), &index(vec![]), 1, &mut |_| Ok(()))
            .is_err()
    );
    assert!(c.step(&r.view(), &idx, 1, &mut |_| Ok(())).is_err()); // poisoned
    let mut c = CommittedStreamCursor::from_certified_start(&r.view(), 0, &idx, &start).unwrap();
    assert_eq!(finish(&mut c, &r, &idx).0, ScanStatus::Exhausted);
    assert_eq!(c.safe_position(), Some(start.closed().replay_position()));
}

#[test]
fn certified_empty_frontier_exhausts_then_admits_only_exact_future_sequence() {
    let (_dir, mut r) = fixture();
    let start = grant(
        missing_cut(&r),
        CertifiedResume::EmptyFrontier {
            next_log_sequence: 9,
            next_object_data_sequence: 12,
            next_undo_data_sequence: 19,
        },
    );
    let mut c =
        CommittedStreamCursor::from_certified_start(&r.view(), 0, &index(vec![]), &start).unwrap();
    let (status, events) = finish(&mut c, &r, &index(vec![]));
    assert_eq!(status, ScanStatus::Exhausted);
    assert!(events.is_empty());
    let b = r.alloc_log_block(STREAM, 9).unwrap();
    write_entries(&mut r, b, &[entry(9, 4, true, TxLogEntryRole::TObjectPub)]);
    let (_, events) = finish(&mut c, &r, &index(vec![b]));
    assert!(
        events
            .iter()
            .any(|e| matches!(e,CommittedScanEvent::Entry{entry,..} if entry.logical_id==9))
    );
    assert_eq!(
        start.resume(),
        CertifiedResume::EmptyFrontier {
            next_log_sequence: 9,
            next_object_data_sequence: 12,
            next_undo_data_sequence: 19
        }
    );
}

#[test]
fn certified_empty_frontier_skips_present_covered_prefix_and_rejects_gap() {
    let (_dir, mut r) = fixture();
    let old = r.alloc_log_block(STREAM, 2).unwrap();
    write_entries(
        &mut r,
        old,
        &[entry(2, 3, true, TxLogEntryRole::TObjectPub)],
    );
    let start = grant(
        missing_cut(&r),
        CertifiedResume::EmptyFrontier {
            next_log_sequence: 9,
            next_object_data_sequence: 12,
            next_undo_data_sequence: 19,
        },
    );
    let idx = index(vec![old]);
    let mut c = CommittedStreamCursor::from_certified_start(&r.view(), 0, &idx, &start).unwrap();
    assert!(finish(&mut c, &r, &idx).1.is_empty());
    let gap = r.alloc_log_block(STREAM, 10).unwrap();
    assert!(
        CommittedStreamCursor::from_certified_start(&r.view(), 0, &index(vec![old, gap]), &start)
            .is_err()
    );
}

#[test]
fn certified_retirement_cannot_skip_a_partial_cut_block_tail() {
    let (_dir, mut r) = fixture();
    let old = r.alloc_log_block(STREAM, 8).unwrap();
    write_entries(
        &mut r,
        old,
        &[
            entry(1, 3, true, TxLogEntryRole::TObjectPub),
            entry(2, 4, true, TxLogEntryRole::TObjectPub),
        ],
    );
    let tail = r.alloc_log_block(STREAM, 9).unwrap();
    let closed = cut(&r, old, 1);
    for resume in [
        CertifiedResume::RequiredTail(position(&r, tail, 0)),
        CertifiedResume::EmptyFrontier {
            next_log_sequence: 9,
            next_object_data_sequence: 12,
            next_undo_data_sequence: 19,
        },
    ] {
        let start = grant(closed, resume);
        assert!(
            CommittedStreamCursor::from_certified_start(
                &r.view(),
                0,
                &index(vec![old, tail]),
                &start
            )
            .is_err()
        );
    }
}

#[test]
fn certified_successor_rejects_stale_generation_wrong_address_and_stream() {
    let (_dir, mut r) = fixture();
    let b = r.alloc_log_block(STREAM, 9).unwrap();
    let other = r.alloc_log_block(STREAM, 9).unwrap();
    let foreign = r.alloc_log_block(8, 9).unwrap();
    let closed = missing_cut(&r);
    let expected = position(&r, b, 0);
    let stale = ReplayPosition {
        generation: expected.generation + 1,
        ..expected
    };
    for (resume, idx) in [
        (CertifiedResume::RequiredTail(stale), index(vec![b])),
        (CertifiedResume::RequiredTail(expected), index(vec![other])),
        (
            CertifiedResume::RequiredTail(expected),
            index(vec![foreign]),
        ),
    ] {
        assert!(
            CommittedStreamCursor::from_certified_start(&r.view(), 0, &idx, &grant(closed, resume))
                .is_err()
        );
    }
}

#[test]
fn certified_rejects_duplicate_regressing_and_gapped_tail_indexes() {
    let (_dir, mut r) = fixture();
    let a = r.alloc_log_block(STREAM, 9).unwrap();
    let b = r.alloc_log_block(STREAM, 10).unwrap();
    let gap = r.alloc_log_block(STREAM, 12).unwrap();
    let start = grant(
        missing_cut(&r),
        CertifiedResume::RequiredTail(position(&r, a, 0)),
    );
    for blocks in [vec![a, a], vec![b, a], vec![a, gap]] {
        assert!(
            CommittedStreamCursor::from_certified_start(&r.view(), 0, &index(blocks), &start)
                .is_err()
        );
    }
}

#[test]
fn certified_scope_and_authority_shape_are_checked_without_old_block_read() {
    let (_dir, r) = fixture();
    let closed = missing_cut(&r);
    let resume = CertifiedResume::EmptyFrontier {
        next_log_sequence: 9,
        next_object_data_sequence: 12,
        next_undo_data_sequence: 19,
    };
    assert!(CertifiedStreamStart::for_test(closed, 0, 21, resume).is_err());
    assert!(CertifiedStreamStart::for_test(closed, 2, 0, resume).is_err());
    assert!(
        CertifiedStreamStart::for_test(
            ClosedLogPosition {
                next_entry: 0,
                ..closed
            },
            2,
            21,
            resume
        )
        .is_err()
    );
    let start = grant(closed, resume);
    assert!(
        CommittedStreamCursor::from_certified_start(&r.view(), 1, &index(vec![]), &start).is_err()
    );
    let wrong = grant(
        ClosedLogPosition {
            incarnation_low: closed.incarnation_low ^ 1,
            ..closed
        },
        resume,
    );
    assert!(
        CommittedStreamCursor::from_certified_start(&r.view(), 0, &index(vec![]), &wrong).is_err()
    );
    let overflow = ClosedLogPosition {
        block_sequence: u32::MAX,
        ..closed
    };
    assert!(CertifiedStreamStart::for_test(overflow, 2, 21, resume).is_err());
}

#[test]
fn certified_mixed_tail_crosses_blocks_and_pending_tail_emits_nothing() {
    let (_dir, mut r) = fixture();
    let a = r.alloc_log_block(STREAM, 9).unwrap();
    let b = r.alloc_log_block(STREAM, 10).unwrap();
    write_entries(
        &mut r,
        a,
        &[entry(1, 4, false, TxLogEntryRole::TMemoryUndo)],
    );
    write_entries(&mut r, b, &[entry(2, 4, true, TxLogEntryRole::TObjectPub)]);
    let start = grant(
        missing_cut(&r),
        CertifiedResume::RequiredTail(position(&r, a, 0)),
    );
    let idx = index(vec![a, b]);
    let mut c = CommittedStreamCursor::from_certified_start(&r.view(), 0, &idx, &start).unwrap();
    let (_, events) = finish(&mut c, &r, &idx);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, CommittedScanEvent::Entry { .. }))
            .count(),
        2
    );
    write_entries(&mut r, b, &[entry(2, 4, false, TxLogEntryRole::TObjectPub)]);
    let mut c = CommittedStreamCursor::from_certified_start(&r.view(), 0, &idx, &start).unwrap();
    let (status, events) = finish(&mut c, &r, &idx);
    assert_eq!(status, ScanStatus::AwaitingCommit);
    assert!(events.is_empty());
}

#[test]
fn raw_closed_position_still_rejects_an_interior_mixed_transaction_cut() {
    let (_dir, mut r) = fixture();
    let b = r.alloc_log_block(STREAM, 8).unwrap();
    write_entries(
        &mut r,
        b,
        &[
            entry(1, 3, false, TxLogEntryRole::TMemoryUndo),
            entry(2, 3, true, TxLogEntryRole::TObjectPub),
        ],
    );
    assert!(cut(&r, b, 1).validate(&r.view(), 0).is_err());
    assert!(cut(&r, b, 2).validate(&r.view(), 0).is_ok());
}

#[test]
fn raw_classifier_keeps_abandoned_interior_and_tail_without_fabricating_commits() {
    let (_dir, mut region) = fixture();
    let block = region.alloc_log_block(STREAM, 0).unwrap();
    write_entries(
        &mut region,
        block,
        &[
            entry(1, 11, false, TxLogEntryRole::TMemoryUndo),
            entry(2, 12, false, TxLogEntryRole::TObjectPub),
            entry(3, 12, true, TxLogEntryRole::TObjectPub),
            entry(4, 13, false, TxLogEntryRole::TMemoryUndo),
        ],
    );
    let mut transactions = Vec::new();
    CommittedStreamCursor::new(region.view().storage_incarnation().unwrap(), STREAM)
        .classify_transactions(&region.view(), &index(vec![block]), &mut |transaction| {
            transactions.push(transaction);
            Ok(())
        })
        .unwrap();
    assert_eq!(
        transactions
            .iter()
            .map(|t| (t.txid, t.entries.len(), t.final_lp.is_some()))
            .collect::<Vec<_>>(),
        vec![(11, 1, false), (12, 2, true), (13, 1, false)]
    );
    assert_eq!(
        transactions[1].final_lp.unwrap(),
        position(&region, block, 2)
    );
}

#[test]
fn raw_classifier_starts_after_exact_certified_boundary_and_rejects_corruption() {
    let (_dir, mut region) = fixture();
    let block = region.alloc_log_block(STREAM, 0).unwrap();
    let covered = entry(1, 3, true, TxLogEntryRole::TObjectPub);
    let pending = entry(2, 4, false, TxLogEntryRole::TMemoryUndo);
    write_entries(&mut region, block, &[covered, pending]);
    let start = grant(cut(&region, block, 1), CertifiedResume::RetainedBoundary);
    let indexed = index(vec![block]);
    let cursor =
        CommittedStreamCursor::from_certified_start(&region.view(), 0, &indexed, &start).unwrap();
    let mut transactions = Vec::new();
    cursor
        .classify_transactions(&region.view(), &indexed, &mut |transaction| {
            transactions.push(transaction);
            Ok(())
        })
        .unwrap();
    assert_eq!(transactions.len(), 1);
    assert_eq!(transactions[0].txid, 4);
    assert!(transactions[0].final_lp.is_none());
    assert_eq!(transactions[0].entries[0].1.entry, 1);
    let mut corrupt = pending;
    corrupt.crc32 ^= 1;
    write_entries(&mut region, block, &[covered, corrupt]);
    let cursor =
        CommittedStreamCursor::from_certified_start(&region.view(), 0, &indexed, &start).unwrap();
    let error = cursor
        .classify_transactions(&region.view(), &indexed, &mut |_| Ok(()))
        .unwrap_err();
    assert!(format!("{error:#}").contains("corrupt committed scan log entry"));
}

mod ranged_tests;
