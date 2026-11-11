use super::super::super::control::inventory::PhysicalInventory;
use super::*;
use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;

fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let dir = tempfile::tempdir().unwrap();
    let r = FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("raw"), 32).unwrap();
    (dir, r)
}
fn entry(id: u64, txid: u32, final_lp: bool) -> TxLogEntry {
    let mut e = TxLogEntry::new(id, 1, (txid << 1) | u32::from(final_lp), u32::MAX, 0);
    e.set_role(TxLogEntryRole::TMemoryUndo);
    e.seal_crc32();
    e
}

#[test]
fn raw_boundaries_match_classifier_at_tiny_budgets_with_same_id_groups_and_tail() {
    let (_dir, mut r) = fixture();
    let stream = r.stream_cursor(7);
    // Two distinct committed groups reuse txid3; txid4 is abandoned, txid6
    // commits and txid7 remains incomplete. Grouping by txid would lose a commit.
    for (id, tx, final_lp) in [
        (1, 3, false),
        (2, 3, true),
        (3, 3, true),
        (4, 4, false),
        (5, 6, true),
        (6, 7, false),
    ] {
        r.append_log_entry(stream, entry(id, tx, final_lp)).unwrap();
    }
    let inventory = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let index = &inventory.streams[&7];
    let inc = r.view().storage_incarnation().unwrap();
    let mut expected = Vec::new();
    CommittedStreamCursor::new(inc, 7)
        .classify_transactions(&r.view(), index, &mut |tx| {
            expected.push(RawTransactionBoundary {
                txid: tx.txid,
                final_lp: tx.final_lp,
            });
            Ok(())
        })
        .unwrap();
    for bytes in [1, 56, 4096] {
        let mut cursor = CommittedStreamCursor::new(inc, 7)
            .into_raw_classifier()
            .unwrap();
        let mut got = Vec::new();
        let mut entries = Vec::new();
        loop {
            let old_boundaries = got.len();
            let p = cursor
                .step_ranged_with_boundary(
                    &r.view(),
                    index,
                    ReadBudget { bytes, work: 1 },
                    &mut |e| {
                        entries.push((e.entry.logical_id, e.committed));
                        Ok(())
                    },
                    &mut |b| {
                        got.push(b);
                        Ok(())
                    },
                )
                .unwrap();
            assert!(p.bytes <= bytes && p.operations <= 1);
            if got.len() != old_boundaries {
                assert_eq!(p.operations, 1);
                assert_eq!(p.bytes, 0, "boundary callback is a separate charged unit");
            }
            if p.status == ScanStatus::Exhausted {
                break;
            }
            assert!(p.operations > 0);
        }
        assert_eq!(got, expected);
        assert_eq!(
            got.iter().map(|b| b.txid).collect::<Vec<_>>(),
            [3, 3, 4, 6, 7]
        );
        assert_eq!(
            entries,
            [
                (1, true),
                (2, true),
                (3, true),
                (4, false),
                (5, true),
                (6, false)
            ]
        );
    }
}

#[test]
fn raw_boundary_callback_error_poisoned_before_group_is_cleared() {
    let (_dir, mut r) = fixture();
    let stream = r.stream_cursor(7);
    r.append_log_entry(stream, entry(1, 3, true)).unwrap();
    let inventory = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let index = &inventory.streams[&7];
    let mut cursor = CommittedStreamCursor::new(r.view().storage_incarnation().unwrap(), 7)
        .into_raw_classifier()
        .unwrap();
    let mut count = 0;
    let error = cursor
        .step_ranged_with_boundary(
            &r.view(),
            index,
            ReadBudget {
                bytes: 10000,
                work: 10000,
            },
            &mut |_| Ok(()),
            &mut |_| {
                count += 1;
                bail!("injected boundary failure")
            },
        )
        .unwrap_err();
    assert!(error.to_string().contains("injected boundary failure"));
    assert_eq!(count, 1);
    assert!(cursor.output.is_some());
    assert!(
        cursor
            .step_ranged_with_boundary(
                &r.view(),
                index,
                ReadBudget { bytes: 1, work: 1 },
                &mut |_| Ok(()),
                &mut |_| {
                    count += 1;
                    Ok(())
                }
            )
            .is_err()
    );
    assert_eq!(count, 1);
}

#[test]
fn raw_corrupt_pending_entry_never_emits_a_transaction_boundary() {
    let (_dir, mut r) = fixture();
    let mut bad = entry(1, 3, false);
    bad.crc32 ^= 1;
    let stream = r.stream_cursor(7);
    let block = r.append_log_entry(stream, bad).unwrap();
    let inventory = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let index = &inventory.streams[&7];
    assert_eq!(index.logs[0].block, block);
    let mut cursor = CommittedStreamCursor::new(r.view().storage_incarnation().unwrap(), 7)
        .into_raw_classifier()
        .unwrap();
    let mut boundaries = 0;
    loop {
        match cursor.step_ranged_with_boundary(
            &r.view(),
            index,
            ReadBudget { bytes: 1, work: 1 },
            &mut |_| Ok(()),
            &mut |_| {
                boundaries += 1;
                Ok(())
            },
        ) {
            Ok(p) => assert_ne!(p.status, ScanStatus::Exhausted),
            Err(e) => {
                assert!(e.to_string().contains("corrupt committed scan log entry"));
                break;
            }
        }
    }
    assert_eq!(boundaries, 0);
}
