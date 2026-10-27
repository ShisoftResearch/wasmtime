use super::*;
use crate::runtime::transaction::{GC_COPY_STREAM, GC_RELOCATION_STREAM, PAGED_GC_STREAM};
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};

fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let dir = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("inventory"), 64).unwrap();
    (dir, region)
}

#[test]
fn inventory_retains_all_maintenance_headers_and_separate_data_floors() {
    let (_dir, mut r) = fixture();
    let ids = [
        7,
        PAGED_GC_STREAM,
        GC_COPY_STREAM,
        GC_RELOCATION_STREAM,
        super::super::GC_CONTROL_STREAM,
        super::super::GC_CARRIER_STREAM,
    ];
    // Ordinary undo allocation precedes unselected control-header construction.
    let undo = TMemory::encode_granule_undo_data_record(
        0,
        1,
        PackedGranuleDomain::TMemory as u16,
        0,
        &[1; 8],
    )
    .unwrap();
    let stream = r.stream_cursor(0x8000_0000 | 7);
    r.append_data_record(stream, &undo).unwrap();
    for id in ids {
        // Reverse physical order must not change logical order, even for GC.
        r.alloc_log_block(id, 1).unwrap();
        r.alloc_log_block(id, 0).unwrap();
        r.alloc_data_chunk(0x4000_0000 | id, 4, 64).unwrap();
        r.alloc_data_chunk(0x4000_0000 | id, 2, 64).unwrap();
    }
    let got = PhysicalInventory::scan(&r.view(), 3).unwrap();
    assert_eq!(got.scope.region, 3);
    assert_eq!(got.streams.len(), ids.len());
    for id in ids {
        let s = &got.streams[&id];
        assert_eq!(
            s.logs.iter().map(|p| p.sequence).collect::<Vec<_>>(),
            [0, 1]
        );
        assert_eq!(s.object_chunks.keys().copied().collect::<Vec<_>>(), [2, 4]);
        assert_eq!(s.next_log_sequence, 2);
        assert_eq!(s.next_object_sequence, 5);
        assert_eq!(s.next_undo_sequence, u32::from(id == 7));
        assert_eq!(s.block_at(&r.view(), 1).unwrap().unwrap().sequence, 1);
        assert!(s.block_at(&r.view(), 2).unwrap().is_none());
    }
}

#[test]
fn inventory_data_only_genesis_is_not_an_omitted_stream() {
    let (_dir, mut r) = fixture();
    r.alloc_data_chunk(0x4000_0000 | 19, 0, 64).unwrap();
    let got = PhysicalInventory::scan(&r.view(), 0).unwrap();
    assert_eq!(got.streams.len(), 1);
    let s = &got.streams[&19];
    assert!(s.logs.is_empty());
    assert_eq!(s.next_log_sequence, 0);
    assert_eq!(s.next_object_sequence, 1);
}

#[test]
fn inventory_duplicate_empty_log_or_data_sequence_is_fatal() {
    for data in [false, true] {
        let (_dir, mut r) = fixture();
        for _ in 0..2 {
            if data {
                r.alloc_data_chunk(0x4000_0007, 0, 64).unwrap();
            } else {
                r.alloc_log_block(super::super::GC_CARRIER_STREAM, 0)
                    .unwrap();
            }
        }
        assert!(PhysicalInventory::scan(&r.view(), 0).is_err());
    }
}

#[test]
fn inventory_rejects_removed_directory_in_both_namespaces() {
    for data in [false, true] {
        let (_dir, mut r) = fixture();
        let id = closed_cuts::REMOVED_DIRECTORY_STREAM;
        if data {
            r.alloc_data_chunk(0x4000_0000 | id, 0, 64).unwrap();
        } else {
            r.alloc_log_block(id, 0).unwrap();
        }
        assert!(PhysicalInventory::scan(&r.view(), 0).is_err());
    }
}

#[test]
fn inventory_checks_every_extent_span_before_returning() {
    for corruption in 0..5 {
        let (_dir, mut r) = fixture();
        let block = r.alloc_data_chunk(0x4000_0007, 0, BLOCK_SIZE + 64).unwrap();
        let mut meta = r.view().block_meta(block + 1).unwrap();
        match corruption {
            0 => meta.generation += 1,
            1 => meta.owner_thread += 1,
            2 => meta.chunk_start += 1,
            3 => meta.chunk_blocks = 0,
            4 => meta.reserved0 = 1,
            _ => unreachable!(),
        }
        PersistentGcRegion::gc_write_block_meta(&mut r, block as usize + 1, meta).unwrap();
        assert!(
            PhysicalInventory::scan(&r.view(), 0).is_err(),
            "case {corruption}"
        );
    }
}

#[test]
fn inventory_rejects_owner_mismatch_and_sequence_exhaustion() {
    let (_dir, mut r) = fixture();
    let b = r.alloc_log_block(7, 0).unwrap();
    let mut m = r.view().block_meta(b).unwrap();
    m.owner_thread = 8;
    PersistentGcRegion::gc_write_block_meta(&mut r, b as usize, m).unwrap();
    assert!(PhysicalInventory::scan(&r.view(), 0).is_err());
    for data in [false, true] {
        let (_dir, mut r) = fixture();
        if data {
            r.alloc_data_chunk(0x4000_0007, u32::MAX, 64).unwrap();
        } else {
            r.alloc_log_block(7, u32::MAX).unwrap();
        }
        assert!(PhysicalInventory::scan(&r.view(), 0).is_err());
    }
}

#[test]
fn inventory_boundary_uses_final_lp_without_reading_bodies() {
    let (_dir, mut r) = fixture();
    let cursor = r.stream_cursor(7);
    for (txid, final_lp) in [(3, false), (3, true), (4, true)] {
        // Deliberately absent bodies: this is metadata capture, not semantic
        // discharge. Later writer validation must prove each retained fact.
        let mut entry = TxLogEntry::new(
            txid as u64,
            txid,
            (txid << 1) | u32::from(final_lp),
            u32::MAX,
            0,
        );
        entry.set_role(TxLogEntryRole::Gc);
        entry.seal_crc32();
        r.append_log_entry(cursor, entry).unwrap();
    }
    let inventory = PhysicalInventory::scan(&r.view(), 2).unwrap();
    let (cut, commits) = inventory.untrimmed_boundary(&r.view(), 7).unwrap();
    let cut = cut.unwrap();
    assert_eq!(
        (
            cut.region,
            cut.stream,
            cut.next_entry,
            cut.final_txid,
            commits
        ),
        (2, 7, 3, 4, 2)
    );
    cut.validate(&r.view(), 2).unwrap();
    let mut tail = TxLogEntry::new(5, 5, 10, u32::MAX, 0);
    tail.set_role(TxLogEntryRole::Gc);
    tail.seal_crc32();
    r.append_log_entry(cursor, tail).unwrap();
    let inventory = PhysicalInventory::scan(&r.view(), 2).unwrap();
    assert!(inventory.untrimmed_boundary(&r.view(), 7).is_err());
}

#[test]
fn inventory_boundary_distinguishes_genesis_missing_prefix_and_wrong_incarnation() {
    let (_dir, mut r) = fixture();
    r.alloc_log_block(7, 1).unwrap();
    r.alloc_data_chunk(0x4000_0013, 0, 64).unwrap();
    let inventory = PhysicalInventory::scan(&r.view(), 0).unwrap();
    assert!(inventory.untrimmed_boundary(&r.view(), 7).is_err());
    assert_eq!(
        inventory.untrimmed_boundary(&r.view(), 19).unwrap(),
        (None, 0)
    );
    assert!(inventory.untrimmed_boundary(&r.view(), 20).is_err());
    let (_other_dir, other) = fixture();
    assert!(inventory.untrimmed_boundary(&other.view(), 19).is_err());
}

#[test]
fn inventory_capture_rejects_abandoned_transaction_even_with_committed_successor() {
    for split_blocks in [false, true] {
        let (_dir, mut r) = fixture();
        let stream = r.stream_cursor(7);
        let mut incomplete = TxLogEntry::new(1, 1, 2, u32::MAX, 0);
        incomplete.set_role(TxLogEntryRole::TMemoryUndo);
        incomplete.seal_crc32();
        r.append_log_entry(stream, incomplete).unwrap();
        let mut complete = TxLogEntry::new(2, 2, 5, u32::MAX, 0);
        complete.set_role(TxLogEntryRole::Gc);
        complete.seal_crc32();
        if split_blocks {
            let block = r.alloc_log_block(7, 1).unwrap();
            // Construct a second physical block without changing the active
            // stream cursor. The capture scan must carry pending txid across it.
            let mut encoded = [0u8; 32];
            encoded[..8].copy_from_slice(&complete.logical_id.to_le_bytes());
            for (i, value) in [
                complete.version,
                complete.tx_meta,
                complete.data_block,
                complete.data_offset,
                complete.crc32,
                complete.entry_meta,
            ]
            .into_iter()
            .enumerate()
            {
                encoded[8 + 4 * i..12 + 4 * i].copy_from_slice(&value.to_le_bytes());
            }
            r.write(
                block as usize * BLOCK_SIZE
                    + size_of::<super::super::super::super::durable_log::LogBlockHeader>(),
                &encoded,
            )
            .unwrap();
            let mut header = r.view().log_block_header(block).unwrap();
            header.entry_count = 1;
            r.write(block as usize * BLOCK_SIZE, &header.as_bytes())
                .unwrap();
        } else {
            r.append_log_entry(stream, complete).unwrap();
        }
        let inventory = PhysicalInventory::scan(&r.view(), 0).unwrap();
        let error = inventory.untrimmed_boundary(&r.view(), 7).unwrap_err();
        assert!(
            error.to_string().contains("abandoned transaction"),
            "{error}"
        );
    }
}

fn capture_entry(id: u64, tx: u32, final_lp: bool) -> TxLogEntry {
    let mut entry = TxLogEntry::new(id, 1, (tx << 1) | u32::from(final_lp), u32::MAX, 0);
    entry.set_role(TxLogEntryRole::TMemoryUndo);
    entry.seal_crc32();
    entry
}

fn capture_write_entries(r: &mut FileBackedMemoryBlockRegion, block: u32, entries: &[TxLogEntry]) {
    let mut header = r.view().log_block_header(block).unwrap();
    header.entry_count = entries.len() as u32;
    r.write(block as usize * BLOCK_SIZE, &header.as_bytes())
        .unwrap();
    for (index, entry) in entries.iter().enumerate() {
        let mut encoded = [0u8; 32];
        encoded[..8].copy_from_slice(&entry.logical_id.to_le_bytes());
        for (i, value) in [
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
            encoded[8 + i * 4..12 + i * 4].copy_from_slice(&value.to_le_bytes());
        }
        r.write(
            block as usize * BLOCK_SIZE
                + size_of::<super::super::super::super::durable_log::LogBlockHeader>()
                + index * size_of::<TxLogEntry>(),
            &encoded,
        )
        .unwrap();
    }
}

fn capture_cut(
    r: &FileBackedMemoryBlockRegion,
    block: u32,
    sequence: u32,
) -> closed_cuts::ClosedLogPosition {
    let incarnation = r.view().storage_incarnation().unwrap();
    closed_cuts::ClosedLogPosition {
        incarnation_high: incarnation.high,
        incarnation_low: incarnation.low,
        region: 0,
        stream: 7,
        log_block: block,
        log_generation: 0,
        block_sequence: sequence,
        next_entry: 1,
        final_txid: 3,
    }
}

#[test]
fn capture_after_certified_cut_ignores_covered_bytes_and_counts_only_new_commits() {
    use super::super::{CertifiedResume, CertifiedStreamStart};
    let (_dir, mut r) = fixture();
    let block = r.alloc_log_block(7, 8).unwrap();
    let mut covered = capture_entry(1, 3, true);
    covered.crc32 ^= 1;
    capture_write_entries(
        &mut r,
        block,
        &[
            covered,
            capture_entry(2, 4, false),
            capture_entry(3, 4, true),
        ],
    );
    let old = capture_cut(&r, block, 8);
    let start =
        CertifiedStreamStart::for_test(old, 2, 21, CertifiedResume::RetainedBoundary).unwrap();
    let inventory = PhysicalInventory::scan(&r.view(), 0).unwrap();
    assert!(inventory.untrimmed_boundary(&r.view(), 7).is_err());
    let (new, commits) = inventory
        .boundary_after(&r.view(), 7, Some(&start))
        .unwrap();
    assert_eq!(commits, 1);
    let new = new.unwrap();
    assert_eq!(
        (
            new.log_block,
            new.block_sequence,
            new.next_entry,
            new.final_txid
        ),
        (block, 8, 3, 4)
    );
}

#[test]
fn capture_after_certified_cut_rejects_abandoned_and_provisional_uncovered_transactions() {
    use super::super::{CertifiedResume, CertifiedStreamStart};
    for abandoned in [false, true] {
        let (_dir, mut r) = fixture();
        let block = r.alloc_log_block(7, 8).unwrap();
        let mut entries = vec![capture_entry(1, 3, true), capture_entry(2, 4, false)];
        if abandoned {
            entries.push(capture_entry(3, 5, true));
        }
        capture_write_entries(&mut r, block, &entries);
        let start = CertifiedStreamStart::for_test(
            capture_cut(&r, block, 8),
            2,
            21,
            CertifiedResume::RetainedBoundary,
        )
        .unwrap();
        let inventory = PhysicalInventory::scan(&r.view(), 0).unwrap();
        let error = inventory
            .boundary_after(&r.view(), 7, Some(&start))
            .unwrap_err();
        assert!(
            error.to_string().contains(if abandoned {
                "abandoned transaction"
            } else {
                "unresolved transaction tail"
            }),
            "{error:#}"
        );
    }
}

#[test]
fn capture_after_empty_authority_preserves_boundary_without_inventing_new_commit() {
    use super::super::{CertifiedResume, CertifiedStreamStart};
    let (_dir, r) = fixture();
    let old = capture_cut(&r, u32::MAX, 8);
    let start = CertifiedStreamStart::for_test(
        old,
        2,
        21,
        CertifiedResume::EmptyFrontier {
            next_log_sequence: 9,
            next_object_data_sequence: 10,
            next_undo_data_sequence: 11,
        },
    )
    .unwrap();
    let inventory = PhysicalInventory::scan(&r.view(), 0).unwrap();
    assert_eq!(
        inventory
            .boundary_after(&r.view(), 7, Some(&start))
            .unwrap(),
        (Some(old), 0)
    );
    assert!(inventory.boundary_after(&r.view(), 7, None).is_err());
    assert!(
        inventory
            .boundary_after(&r.view(), 8, Some(&start))
            .is_err()
    );
}

#[test]
fn capture_after_retired_prefix_reads_only_exact_successor_and_rejects_abandoned_tail() {
    use super::super::{CertifiedResume, CertifiedStreamStart};
    let (_dir, mut r) = fixture();
    let tail = r.alloc_log_block(7, 9).unwrap();
    let old = capture_cut(&r, u32::MAX, 8);
    let first = super::super::super::committed_scan::ReplayPosition {
        incarnation: r.view().storage_incarnation().unwrap(),
        stream: 7,
        block: tail,
        generation: 0,
        sequence: 9,
        entry: 0,
    };
    let start =
        CertifiedStreamStart::for_test(old, 2, 21, CertifiedResume::RequiredTail(first)).unwrap();
    let inventory = PhysicalInventory::scan(&r.view(), 0).unwrap();
    assert_eq!(
        inventory
            .boundary_after(&r.view(), 7, Some(&start))
            .unwrap(),
        (Some(old), 0)
    );
    capture_write_entries(
        &mut r,
        tail,
        &[capture_entry(2, 4, false), capture_entry(3, 5, true)],
    );
    let inventory = PhysicalInventory::scan(&r.view(), 0).unwrap();
    assert!(
        inventory
            .boundary_after(&r.view(), 7, Some(&start))
            .unwrap_err()
            .to_string()
            .contains("abandoned transaction")
    );
}

#[test]
fn capture_strict_cursor_rechecks_owner_after_inventory_capture() {
    let (_dir, mut r) = fixture();
    let stream = r.stream_cursor(7);
    let block = r
        .append_log_entry(stream, capture_entry(1, 3, true))
        .unwrap();
    let inventory = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let mut meta = r.view().block_meta(block).unwrap();
    meta.owner_thread = 8;
    PersistentGcRegion::gc_write_block_meta(&mut r, block as usize, meta).unwrap();
    assert!(inventory.untrimmed_boundary(&r.view(), 7).is_err());
}
