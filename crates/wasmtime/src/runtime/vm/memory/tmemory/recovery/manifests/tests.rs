use super::super::control::inventory::PhysicalInventory;
use super::super::undo_recovery::test_support as support;
use super::validation::PgcManifestValidationCursor;
use super::*;
use crate::runtime::transaction::{PAGED_GC_STREAM, durable_gc::ReadBudget};
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};

fn fixture(name: &str) -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let d = tempfile::tempdir().unwrap();
    let r = FileBackedMemoryBlockRegion::create_for_test(&d.path().join(name), 64).unwrap();
    (d, r)
}
fn append(
    r: &mut FileBackedMemoryBlockRegion,
    sequence: u64,
    payload: &[u8],
) -> (TxLogEntry, usize) {
    // GC wrappers use the object-data namespace while their LPs use PGC.
    let data = r.stream_cursor(0x4000_0000 | PAGED_GC_STREAM);
    let record = RecoveredGcRecord {
        stream_id: PAGED_GC_STREAM,
        txid: sequence as u32,
        epoch: 1,
        sequence,
        payload: payload.to_vec(),
    };
    let location = r
        .append_data_record(data, &record.encode().unwrap())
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
        .set_data_block_generation(r.view().block_meta(location.data_block).unwrap().generation)
        .unwrap();
    entry.seal_crc32();
    let log = r.stream_cursor(PAGED_GC_STREAM);
    r.append_log_entry(log, entry).unwrap();
    (
        entry,
        location.data_block as usize * BLOCK_SIZE + location.data_offset as usize,
    )
}
fn inventories(regions: &[&FileBackedMemoryBlockRegion]) -> Vec<Arc<PhysicalInventory>> {
    regions
        .iter()
        .enumerate()
        .map(|(i, r)| Arc::new(PhysicalInventory::scan(&r.view(), i as u32).unwrap()))
        .collect()
}
const BUDGETS: [ReadBudget; 3] = [
    ReadBudget { bytes: 1, work: 1 },
    ReadBudget { bytes: 56, work: 3 },
    ReadBudget {
        bytes: u64::MAX,
        work: u64::MAX,
    },
];
fn drain(
    gate: &mut PgcManifestValidationCursor,
    reader: &GcPageReader,
    inventories: &[Arc<PhysicalInventory>],
    sources: &[Arc<support::CountingSource>],
    budget: ReadBudget,
) -> Result<()> {
    for _ in 0..500_000 {
        let before = support::bytes(sources);
        let result = gate.step(reader, inventories, None, budget);
        assert!(support::bytes(sources) - before <= budget.bytes);
        let p = result?;
        assert_eq!(p.bytes, support::bytes(sources) - before);
        assert!(p.work <= budget.work);
        if p.done {
            return Ok(());
        }
        assert!(p.work > 0 || p.bytes > 0);
    }
    panic!("finite PGC gate did not complete")
}
#[test]
fn sliced_latest_root_matches_legacy_and_ignores_superseded_payload_crc() {
    let (_d, mut r) = fixture("large-root");
    let (_, old_at) = append(&mut r, 1, b"GCM1old");
    let mut payload = vec![0x55; 60_000];
    payload[..4].copy_from_slice(b"GCM1");
    let (_, latest_at) = append(&mut r, 2, &payload);
    r.write(old_at + 40, &[0xff]).unwrap();
    let mut legacy = LatestManifestCursor::default();
    while !legacy.step(&r.view(), 0, 256).unwrap() {}
    assert_eq!(
        legacy.latest().unwrap().block as usize * BLOCK_SIZE
            + legacy.latest().unwrap().offset as usize,
        latest_at
    );
    let inv = inventories(&[&r]);
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&r]);
        sources[0].forbid(old_at + 40, 3);
        let mut gate = PgcManifestValidationCursor::new();
        drain(&mut gate, &reader, &inv, &sources, budget).unwrap();
        gate.finish().unwrap();
    }
}
#[test]
fn corrupt_latest_root_never_falls_back_at_tiny_or_large_budgets() {
    let (_d, mut r) = fixture("bad-root");
    append(&mut r, 1, b"GCM1older");
    let (_, at) = append(&mut r, 2, b"GCM1latest");
    r.write(at + 40, &[0xff]).unwrap();
    let mut legacy = LatestManifestCursor::default();
    assert!(legacy.step(&r.view(), 0, 4096).is_err());
    let inv = inventories(&[&r]);
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&r]);
        let mut gate = PgcManifestValidationCursor::new();
        assert!(drain(&mut gate, &reader, &inv, &sources, budget).is_err());
        assert!(gate.finish().is_err());
    }
}
#[test]
fn duplicate_latest_identity_rejects_within_region_and_across_cohort() {
    let (_a, mut a) = fixture("a");
    let (_b, mut b) = fixture("b");
    append(&mut a, 1, b"GCM1same");
    append(&mut b, 1, b"GCM1other");
    let inv = inventories(&[&a, &b]);
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&a, &b]);
        let mut gate = PgcManifestValidationCursor::new();
        let error = drain(&mut gate, &reader, &inv, &sources, budget).unwrap_err();
        assert!(format!("{error:#}").contains("conflicting duplicate"));
    }
    append(&mut a, 1, b"GCM1also");
    let inv = inventories(&[&a]);
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&a]);
        let mut gate = PgcManifestValidationCursor::new();
        assert!(drain(&mut gate, &reader, &inv, &sources, budget).is_err());
    }
}
#[test]
fn no_control_pgc_does_not_require_sequence_zero_or_an_ordinary_prefix() {
    let (_d, mut r) = fixture("retired-prefix");
    append(&mut r, 1, b"GCM1snapshot");
    let index = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let block = index.streams[&PAGED_GC_STREAM].logs[0].block;
    let mut header = r.view().log_block_header(block).unwrap();
    header.block_seq = 18;
    r.write(block as usize * BLOCK_SIZE, &header.as_bytes())
        .unwrap();
    let mut legacy = LatestManifestCursor::default();
    while !legacy.step(&r.view(), 0, 256).unwrap() {}
    assert!(legacy.latest().is_some());
    let inv = inventories(&[&r]);
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&r]);
        let mut gate = PgcManifestValidationCursor::new();
        drain(&mut gate, &reader, &inv, &sources, budget).unwrap();
        gate.finish().unwrap();
    }
}
#[test]
fn no_control_provisional_pgc_entry_and_incomplete_finish_fail_closed() {
    assert!(PgcManifestValidationCursor::new().finish().is_err());
    let (_d, mut r) = fixture("pending");
    let (mut entry, _) = append(&mut r, 1, b"GCM1snapshot");
    let inv = inventories(&[&r]);
    let block = inv[0].streams[&PAGED_GC_STREAM].logs[0].block;
    entry.tx_meta &= !1;
    r.write(
        block as usize * BLOCK_SIZE
            + size_of::<super::super::super::durable_log::LogBlockHeader>()
            + 12,
        &entry.tx_meta.to_le_bytes(),
    )
    .unwrap();
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&r]);
        let mut gate = PgcManifestValidationCursor::new();
        assert!(drain(&mut gate, &reader, &inv, &sources, budget).is_err());
        assert!(gate.finish().is_err());
    }
}
