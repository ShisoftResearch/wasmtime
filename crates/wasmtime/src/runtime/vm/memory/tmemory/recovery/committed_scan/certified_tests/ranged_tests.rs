//! Differential replay and actual physical byte accounting, including mapped
//! metadata access that would silently escape a count of just LP bytes.
use super::*;
use crate::runtime::transaction::durable_gc::ReadBudget;
use crate::runtime::vm::block_region::{BlockRegionBackend, RegionChunk};
use core::sync::atomic::{AtomicU64, Ordering};

struct ResidentIndex(Vec<IndexedLogBlock>);
impl RecoveryLogIndex for ResidentIndex {
    fn block_at(
        &self,
        _: &BlockRegionBackendView<'_>,
        ordinal: usize,
    ) -> Result<Option<IndexedLogBlock>> {
        self.resident_block_at(ordinal)
    }
    fn resident_block_at(&self, ordinal: usize) -> Result<Option<IndexedLogBlock>> {
        Ok(self.0.get(ordinal).copied())
    }
}
fn resident(region: &FileBackedMemoryBlockRegion, blocks: &[u32]) -> ResidentIndex {
    ResidentIndex(
        blocks
            .iter()
            .map(|&block| {
                let p = position(region, block, 0);
                IndexedLogBlock {
                    block,
                    generation: p.generation,
                    sequence: p.sequence,
                }
            })
            .collect(),
    )
}

struct Counted<'a> {
    view: BlockRegionBackendView<'a>,
    bytes: AtomicU64,
}
impl BlockRegionBackend for Counted<'_> {
    fn block_size(&self) -> usize {
        self.view.block_size()
    }
    fn num_blocks(&self) -> usize {
        self.view.num_blocks()
    }
    fn bytes_len(&self) -> usize {
        self.view.bytes_len()
    }
    fn line_mark_count(&self) -> usize {
        0
    }
    fn alloc_chunk(&mut self, _: usize) -> Result<RegionChunk> {
        bail!("read-only fixture")
    }
    fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
        self.bytes.fetch_add(len as u64, Ordering::Relaxed);
        self.view.read(offset, len)
    }
    fn write(&mut self, _: usize, _: &[u8]) -> Result<()> {
        bail!("read-only fixture")
    }
    fn flush(&self, _: usize, _: usize) -> Result<()> {
        bail!("read-only fixture")
    }
    fn fence(&self) -> Result<()> {
        bail!("read-only fixture")
    }
    // No block_meta override: a hidden synchronous metadata call fails.
}
impl<'a> Counted<'a> {
    fn new(region: &'a FileBackedMemoryBlockRegion) -> Self {
        Self {
            view: region.view(),
            bytes: AtomicU64::new(0),
        }
    }
    fn view(&self) -> BlockRegionBackendView<'_> {
        BlockRegionBackendView::new(self)
    }
    fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
}

const BUDGETS: [ReadBudget; 4] = [
    ReadBudget { bytes: 1, work: 1 },
    ReadBudget { bytes: 56, work: 1 },
    ReadBudget {
        bytes: 56,
        work: u64::MAX,
    },
    ReadBudget {
        bytes: u64::MAX,
        work: u64::MAX,
    },
];
fn drain_ranged(
    cursor: &mut CommittedStreamCursor,
    region: &FileBackedMemoryBlockRegion,
    idx: &dyn RecoveryLogIndex,
    budget: ReadBudget,
) -> (ScanStatus, Vec<CommittedScanEvent>) {
    let counted = Counted::new(region);
    let mut events = Vec::new();
    for _ in 0..500_000 {
        let before = counted.bytes();
        let mut callbacks = 0;
        let p = cursor
            .step_ranged(&counted.view(), idx, budget, &mut |e| {
                callbacks += 1;
                events.push(e);
                Ok(())
            })
            .unwrap();
        assert_eq!(p.bytes, counted.bytes() - before);
        assert!(p.bytes <= budget.bytes && p.operations as u64 <= budget.work);
        assert!(callbacks <= p.operations);
        assert!(p.operations > 0);
        if p.status != ScanStatus::More {
            return (p.status, events);
        }
    }
    panic!("finite ranged scan did not terminate")
}
fn event_strings(events: &[CommittedScanEvent]) -> Vec<String> {
    events.iter().map(|e| format!("{e:?}")).collect()
}
fn drain_builder(
    start: CertifiedStreamStart,
    region: &FileBackedMemoryBlockRegion,
    idx: &dyn RecoveryLogIndex,
    budget: ReadBudget,
) -> Result<CommittedStreamCursor> {
    let counted = Counted::new(region);
    let mut builder = CertifiedReplayCursorBuilder::from_start(start, 0);
    for _ in 0..500_000 {
        let before = counted.bytes();
        let p = builder.step_ranged(&counted.view(), idx, budget)?;
        assert_eq!(p.bytes, counted.bytes() - before);
        assert!(p.bytes <= budget.bytes && p.operations as u64 <= budget.work);
        if p.status == ScanStatus::Exhausted {
            return builder.finish();
        }
        assert!(p.operations > 0);
    }
    panic!("finite ranged builder did not terminate")
}

#[test]
fn staged_metadata_and_large_cross_block_transaction_match_original_step() {
    let (_d, mut r) = fixture();
    let mut blocks = Vec::new();
    for sequence in 0..4 {
        let block = r.alloc_log_block(STREAM, sequence).unwrap();
        let entries: Vec<_> = (0..60)
            .map(|i| {
                entry(
                    (sequence * 60 + i) as u64,
                    4,
                    sequence == 3 && i == 59,
                    if i % 3 == 0 {
                        TxLogEntryRole::TMemoryUndo
                    } else {
                        TxLogEntryRole::TObjectPub
                    },
                )
            })
            .collect();
        write_entries(&mut r, block, &entries);
        blocks.push(block);
    }
    let idx = resident(&r, &blocks);
    let incarnation = r.view().storage_incarnation().unwrap();
    let mut original = CommittedStreamCursor::new(incarnation, STREAM);
    let mut expected = Vec::new();
    let status = loop {
        let p = original
            .step(&r.view(), &idx, 4096, &mut |e| {
                expected.push(e);
                Ok(())
            })
            .unwrap();
        if p.status != ScanStatus::More {
            break p.status;
        }
    };
    assert_eq!(
        expected
            .iter()
            .filter(|e| matches!(e, CommittedScanEvent::Entry { .. }))
            .count(),
        240
    );
    for budget in BUDGETS {
        let mut cursor = CommittedStreamCursor::new(incarnation, STREAM);
        let (actual_status, actual) = drain_ranged(&mut cursor, &r, &idx, budget);
        assert_eq!(actual_status, status);
        assert_eq!(event_strings(&actual), event_strings(&expected));
        assert_eq!(cursor.safe_position(), original.safe_position());
    }
}

#[test]
fn ranged_certified_builder_and_replay_skip_corrupt_covered_bytes() {
    let (_d, mut r) = fixture();
    let block = r.alloc_log_block(STREAM, 8).unwrap();
    let mut covered = entry(1, 3, true, TxLogEntryRole::TObjectPub);
    covered.crc32 ^= 1;
    write_entries(
        &mut r,
        block,
        &[
            covered,
            entry(2, 4, false, TxLogEntryRole::TMemoryUndo),
            entry(3, 4, true, TxLogEntryRole::TObjectPub),
            entry(4, 5, false, TxLogEntryRole::TObjectPub),
        ],
    );
    let start = grant(cut(&r, block, 1), CertifiedResume::RetainedBoundary);
    let idx = resident(&r, &[block]);
    let mut original =
        CommittedStreamCursor::from_certified_start(&r.view(), 0, &idx, &start).unwrap();
    let (status, expected) = finish(&mut original, &r, &idx);
    for budget in BUDGETS {
        let mut cursor = drain_builder(start, &r, &idx, budget).unwrap();
        let (actual_status, actual) = drain_ranged(&mut cursor, &r, &idx, budget);
        assert_eq!(actual_status, ScanStatus::AwaitingCommit);
        assert_eq!(actual_status, status);
        assert_eq!(event_strings(&actual), event_strings(&expected));
        assert_eq!(cursor.safe_position(), original.safe_position());
    }
}

#[test]
fn ranged_unresolved_lp_is_revisited_after_later_commit() {
    let (_d, mut r) = fixture();
    let block = r.alloc_log_block(STREAM, 0).unwrap();
    let pending = entry(7, 4, false, TxLogEntryRole::TObjectPub);
    write_entries(&mut r, block, &[pending]);
    let idx = resident(&r, &[block]);
    let inc = r.view().storage_incarnation().unwrap();
    for budget in BUDGETS {
        write_entries(&mut r, block, &[pending]);
        let mut cursor = CommittedStreamCursor::new(inc, STREAM);
        let (status, events) = drain_ranged(&mut cursor, &r, &idx, budget);
        assert_eq!(status, ScanStatus::AwaitingCommit);
        assert!(events.is_empty());
        write_entries(
            &mut r,
            block,
            &[entry(7, 4, true, TxLogEntryRole::TObjectPub)],
        );
        let (status, events) = drain_ranged(&mut cursor, &r, &idx, budget);
        assert_eq!(status, ScanStatus::Exhausted);
        assert_eq!(events.len(), 3);
        assert!(matches!(events[2], CommittedScanEvent::Commit { .. }));
    }
}

#[test]
fn certified_builder_rejects_missing_gap_order_tail_and_entry_bounds_at_every_budget() {
    let (_d, mut r) = fixture();
    let a = r.alloc_log_block(STREAM, 8).unwrap();
    let b = r.alloc_log_block(STREAM, 9).unwrap();
    let c = r.alloc_log_block(STREAM, 11).unwrap();
    write_entries(&mut r, a, &[entry(1, 3, true, TxLogEntryRole::TObjectPub)]);
    let closed = cut(&r, a, 1);
    let tail = grant(closed, CertifiedResume::RequiredTail(position(&r, b, 0)));
    let retained = grant(closed, CertifiedResume::RetainedBoundary);
    let mut too_far = closed;
    too_far.next_entry = 2;
    let bounds = grant(too_far, CertifiedResume::RetainedBoundary);
    for (start, blocks) in [
        (tail, vec![a]),
        (retained, vec![a, b, c]),
        (retained, vec![b, a]),
        (bounds, vec![a, b]),
    ] {
        let idx = resident(&r, &blocks);
        assert!(CommittedStreamCursor::from_certified_start(&r.view(), 0, &idx, &start).is_err());
        for budget in BUDGETS {
            assert!(drain_builder(start, &r, &idx, budget).is_err());
        }
    }
    // A retired cut block must not retain an uncovered entry even when its
    // exact required successor is present.
    write_entries(
        &mut r,
        a,
        &[
            entry(1, 3, true, TxLogEntryRole::TObjectPub),
            entry(2, 4, false, TxLogEntryRole::TObjectPub),
        ],
    );
    let idx = resident(&r, &[a, b]);
    for budget in BUDGETS {
        assert!(drain_builder(tail, &r, &idx, budget).is_err());
    }
}

#[test]
fn exact_empty_frontier_accepts_empty_or_next_tail_but_refuses_later_tail() {
    let (_d, mut r) = fixture();
    let closed = missing_cut(&r);
    let start = grant(
        closed,
        CertifiedResume::EmptyFrontier {
            next_log_sequence: 9,
            next_object_data_sequence: 0,
            next_undo_data_sequence: 0,
        },
    );
    let next = r.alloc_log_block(STREAM, 9).unwrap();
    let later = r.alloc_log_block(STREAM, 10).unwrap();
    for budget in BUDGETS {
        for blocks in [vec![], vec![next]] {
            let idx = resident(&r, &blocks);
            let mut cursor = drain_builder(start, &r, &idx, budget).unwrap();
            let (status, events) = drain_ranged(&mut cursor, &r, &idx, budget);
            assert_eq!(status, ScanStatus::Exhausted);
            assert!(events.is_empty());
        }
        assert!(drain_builder(start, &r, &resident(&r, &[later]), budget).is_err());
    }
}

#[test]
fn sliced_builder_does_not_mint_authority_before_completion_or_after_error() {
    let (_d, mut r) = fixture();
    let block = r.alloc_log_block(STREAM, 8).unwrap();
    write_entries(
        &mut r,
        block,
        &[entry(1, 3, true, TxLogEntryRole::TObjectPub)],
    );
    let start = grant(cut(&r, block, 1), CertifiedResume::RetainedBoundary);
    let idx = resident(&r, &[block]);
    assert!(
        CertifiedReplayCursorBuilder::from_start(start, 0)
            .finish()
            .is_err()
    );
    let mut builder = CertifiedReplayCursorBuilder::from_start(start, 0);
    let p = builder.step(&r.view(), &idx, 1).unwrap();
    assert_eq!(p.operations, 1);
    assert_eq!(p.status, ScanStatus::More);
    assert!(builder.finish().is_err());
    let mut builder = CertifiedReplayCursorBuilder::from_start(start, 1);
    assert!(
        builder
            .step_ranged(
                &r.view(),
                &idx,
                ReadBudget {
                    bytes: u64::MAX,
                    work: u64::MAX
                }
            )
            .is_err()
    );
    assert!(builder.step(&r.view(), &idx, 1).is_err());
    assert!(builder.finish().is_err());
}

#[test]
fn ranged_entry_corruption_and_callback_error_poison_without_commit() {
    let (_d, mut r) = fixture();
    let block = r.alloc_log_block(STREAM, 0).unwrap();
    let mut bad = entry(1, 3, false, TxLogEntryRole::TObjectPub);
    bad.crc32 ^= 1;
    write_entries(&mut r, block, &[bad]);
    let idx = resident(&r, &[block]);
    for budget in BUDGETS {
        let mut cursor =
            CommittedStreamCursor::new(r.view().storage_incarnation().unwrap(), STREAM);
        let counted = Counted::new(&r);
        loop {
            let before = counted.bytes();
            let result = cursor.step_ranged(&counted.view(), &idx, budget, &mut |_| {
                panic!("corrupt entry emitted")
            });
            assert!(counted.bytes() - before <= budget.bytes);
            if result.is_err() {
                break;
            }
        }
        assert!(
            cursor
                .step_ranged(&r.view(), &idx, budget, &mut |_| Ok(()))
                .is_err()
        );
        assert!(cursor.safe_position().is_none());
    }
    write_entries(
        &mut r,
        block,
        &[entry(1, 3, true, TxLogEntryRole::TObjectPub)],
    );
    let mut cursor = CommittedStreamCursor::new(r.view().storage_incarnation().unwrap(), STREAM);
    let budget = ReadBudget {
        bytes: u64::MAX,
        work: u64::MAX,
    };
    assert!(
        cursor
            .step_ranged(&r.view(), &idx, budget, &mut |_| bail!("consumer failure"))
            .is_err()
    );
    assert!(
        cursor
            .step_ranged(&r.view(), &idx, budget, &mut |_| Ok(()))
            .is_err()
    );
    assert!(cursor.safe_position().is_none());
}

#[test]
fn ranged_abandonment_gc_roles_and_capture_rejection_match_original() {
    let (_d, mut r) = fixture();
    let block = r.alloc_log_block(STREAM, 0).unwrap();
    write_entries(
        &mut r,
        block,
        &[
            entry(1, 11, false, TxLogEntryRole::TMemoryUndo),
            entry(2, 12, false, TxLogEntryRole::Gc),
            entry(3, 12, true, TxLogEntryRole::Gc),
            entry(4, 13, false, TxLogEntryRole::TObjectPub),
        ],
    );
    let idx = resident(&r, &[block]);
    let inc = r.view().storage_incarnation().unwrap();
    let (status, expected) = finish(&mut CommittedStreamCursor::new(inc, STREAM), &r, &idx);
    for budget in BUDGETS {
        let mut cursor = CommittedStreamCursor::new(inc, STREAM);
        let (actual_status, events) = drain_ranged(&mut cursor, &r, &idx, budget);
        assert_eq!(actual_status, status);
        assert_eq!(event_strings(&events), event_strings(&expected));
        let mut capture = CommittedStreamCursor::new(inc, STREAM).require_complete_transactions();
        loop {
            match capture.step_ranged(&r.view(), &idx, budget, &mut |_| {
                panic!("abandoned capture emitted")
            }) {
                Ok(progress) => assert_eq!(progress.status, ScanStatus::More),
                Err(_) => break,
            }
        }
        assert!(
            capture
                .step_ranged(&r.view(), &idx, budget, &mut |_| Ok(()))
                .is_err()
        );
    }
}

#[test]
fn ranged_certified_uncovered_crc_role_and_header_corruption_fail_closed() {
    let (_d, mut r) = fixture();
    let block = r.alloc_log_block(STREAM, 8).unwrap();
    let covered = entry(1, 3, true, TxLogEntryRole::TObjectPub);
    write_entries(&mut r, block, &[covered]);
    let start = grant(cut(&r, block, 1), CertifiedResume::RetainedBoundary);
    let idx = resident(&r, &[block]);
    let mut crc = entry(2, 4, false, TxLogEntryRole::TObjectPub);
    crc.crc32 ^= 1;
    let mut role = entry(2, 4, false, TxLogEntryRole::TObjectPub);
    role.entry_meta = 3;
    role.seal_crc32();
    // Role code 3 is the Redo image role, valid only in Redo builds.
    let corrupt = if crate::runtime::vm::memory::tmemory::REDO_FORMAT {
        vec![crc]
    } else {
        vec![crc, role]
    };
    for bad in corrupt {
        write_entries(&mut r, block, &[covered, bad]);
        for budget in BUDGETS {
            let mut cursor = drain_builder(start, &r, &idx, budget).unwrap();
            let counted = Counted::new(&r);
            loop {
                let before = counted.bytes();
                let result = cursor.step_ranged(&counted.view(), &idx, budget, &mut |_| {
                    panic!("corrupt certified tail emitted")
                });
                assert!(counted.bytes() - before <= budget.bytes);
                if result.is_err() {
                    break;
                }
            }
            assert!(
                cursor
                    .step_ranged(&r.view(), &idx, budget, &mut |_| Ok(()))
                    .is_err()
            );
            assert_eq!(
                cursor.safe_position(),
                Some(start.closed().replay_position())
            );
        }
    }
    // Corrupt an actual ranged-decoded header after the descriptor snapshot.
    let mut header = r.view().log_block_header(block).unwrap();
    header.block_seq += 1;
    r.write(block as usize * BLOCK_SIZE, &header.as_bytes())
        .unwrap();
    for budget in BUDGETS {
        assert!(drain_builder(start, &r, &idx, budget).is_err());
    }
}

#[test]
fn raw_ranged_classification_matches_vector_oracle_across_abandonment_and_empty_tail() {
    let (_d, mut r) = fixture();
    let a = r.alloc_log_block(STREAM, 0).unwrap();
    let b = r.alloc_log_block(STREAM, 1).unwrap();
    let empty_tail = r.alloc_log_block(STREAM, 2).unwrap();
    write_entries(
        &mut r,
        a,
        &[
            entry(1, 11, false, TxLogEntryRole::TMemoryUndo),
            entry(2, 11, false, TxLogEntryRole::TMemoryUndo),
        ],
    );
    write_entries(
        &mut r,
        b,
        &[
            entry(3, 12, false, TxLogEntryRole::TMemoryUndo),
            entry(4, 12, true, TxLogEntryRole::TObjectPub),
            entry(5, 13, false, TxLogEntryRole::TMemoryUndo),
        ],
    );
    let idx = resident(&r, &[a, b, empty_tail]);
    let inc = r.view().storage_incarnation().unwrap();
    let mut expected = Vec::new();
    CommittedStreamCursor::new(inc, STREAM)
        .classify_transactions(&r.view(), &idx, &mut |transaction| {
            for (entry, position) in transaction.entries {
                expected.push(format!(
                    "{:?}:{:?}:{}",
                    entry,
                    position,
                    transaction.final_lp.is_some()
                ));
            }
            Ok(())
        })
        .unwrap();
    for budget in BUDGETS {
        let counted = Counted::new(&r);
        let mut raw = CommittedStreamCursor::new(inc, STREAM)
            .into_raw_classifier()
            .unwrap();
        let mut actual = Vec::new();
        let mut complete = false;
        for _ in 0..100_000 {
            let before = counted.bytes();
            let p = raw
                .step_ranged(&counted.view(), &idx, budget, &mut |event| {
                    actual.push(format!(
                        "{:?}:{:?}:{}",
                        event.entry, event.position, event.committed
                    ));
                    Ok(())
                })
                .unwrap();
            assert_eq!(p.bytes, counted.bytes() - before);
            assert!(p.bytes <= budget.bytes && p.operations as u64 <= budget.work);
            if p.status == ScanStatus::Exhausted {
                complete = true;
                break;
            }
            assert_eq!(p.status, ScanStatus::More);
        }
        assert!(complete, "finite raw classification did not finish");
        assert_eq!(actual, expected);
    }
}

#[test]
fn raw_ranged_selected_start_skips_covered_corruption_and_keeps_pending_tail() {
    let (_d, mut r) = fixture();
    let block = r.alloc_log_block(STREAM, 8).unwrap();
    let mut covered = entry(1, 3, true, TxLogEntryRole::TObjectPub);
    covered.crc32 ^= 1;
    write_entries(
        &mut r,
        block,
        &[covered, entry(2, 4, false, TxLogEntryRole::TMemoryUndo)],
    );
    let start = grant(cut(&r, block, 1), CertifiedResume::RetainedBoundary);
    let idx = resident(&r, &[block]);
    for budget in BUDGETS {
        let cursor = drain_builder(start, &r, &idx, budget).unwrap();
        let mut raw = cursor.into_raw_classifier().unwrap();
        let counted = Counted::new(&r);
        let mut events = Vec::new();
        let mut complete = false;
        for _ in 0..100_000 {
            let before = counted.bytes();
            let p = raw
                .step_ranged(&counted.view(), &idx, budget, &mut |event| {
                    events.push(event);
                    Ok(())
                })
                .unwrap();
            assert_eq!(p.bytes, counted.bytes() - before);
            assert!(p.bytes <= budget.bytes && p.operations as u64 <= budget.work);
            if p.status == ScanStatus::Exhausted {
                complete = true;
                break;
            }
        }
        assert!(complete);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].entry.logical_id, 2);
        assert!(!events[0].committed);
    }
}
