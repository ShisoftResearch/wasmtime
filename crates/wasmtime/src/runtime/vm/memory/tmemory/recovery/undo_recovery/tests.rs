use super::super::committed_scan::{
    CommittedPublicationIdentity, CommittedScanEvent, ReplayPosition,
};
use super::super::control::inventory::PhysicalInventory;
use super::test_support as support;
use super::validation::UndoValidationCursor;
use super::*;
use crate::runtime::transaction::durable_gc::ReadBudget;
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};

fn fixture(name: &str) -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let d = tempfile::tempdir().unwrap();
    let r = FileBackedMemoryBlockRegion::create_for_test(&d.path().join(name), 32).unwrap();
    (d, r)
}
fn append_undo(
    r: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    logical: u64,
    version: u32,
    txid: u32,
    committed: bool,
) -> TxLogEntry {
    let mut header = TxDataRecordHeader {
        logical_id: logical,
        version,
        kind: PackedGranuleDomain::TMemory as u16,
        role: 0,
        payload_len: 64,
        type_info: 0,
    };
    header.set_role(TxDataRecordRole::TMemoryUndo);
    let mut bytes = header.as_bytes().to_vec();
    bytes.extend_from_slice(&[0x5a; 64]);
    // Production separates the undo allocation namespace from the log stream.
    let data = r.stream_cursor(0x8000_0000 | stream);
    let location = r.append_data_record(data, &bytes).unwrap();
    let mut entry = TxLogEntry::new(
        logical,
        version,
        (txid << 1) | u32::from(committed),
        location.data_block,
        location.data_offset,
    );
    entry.set_role(TxLogEntryRole::TMemoryUndo);
    entry
        .set_data_block_generation(r.view().block_meta(location.data_block).unwrap().generation)
        .unwrap();
    entry.seal_crc32();
    let log = r.stream_cursor(stream);
    r.append_log_entry(log, entry).unwrap();
    entry
}
fn event(r: &FileBackedMemoryBlockRegion, stream: u32, entry: TxLogEntry) -> CommittedScanEvent {
    let inc = r.view().storage_incarnation().unwrap();
    let p = ReplayPosition {
        incarnation: inc,
        stream,
        block: 0,
        generation: 0,
        sequence: 0,
        entry: 0,
    };
    CommittedScanEvent::Entry {
        entry,
        position: p,
        publication: CommittedPublicationIdentity {
            txid: super::txid(entry),
            final_lp: p,
            ordinal: 0,
        },
    }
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
    gate: &mut UndoValidationCursor,
    reader: &GcPageReader,
    inventories: &[Arc<PhysicalInventory>],
    sources: &[Arc<support::CountingSource>],
    budget: ReadBudget,
) -> Result<()> {
    for _ in 0..200_000 {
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
    panic!("finite undo gate did not finish")
}
#[test]
fn cohort_floor_suppresses_obsolete_abandoned_and_unresolved_undo_body_reads() {
    let (_a, mut a) = fixture("pending");
    let (_b, mut b) = fixture("committed");
    let pending = append_undo(&mut a, 7, 55, 1, 1, false);
    // A transaction change abandons the first undo; another unresolved tail
    // has the same obsolete version and must also avoid its header/body.
    let tail = append_undo(&mut a, 7, 55, 1, 2, false);
    let committed = append_undo(&mut b, 8, 55, 2, 1, true);
    let inv = inventories(&[&a, &b]);
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&a, &b]);
        for entry in [pending, tail] {
            sources[0].forbid(
                entry.data_block as usize * BLOCK_SIZE + entry.data_offset as usize,
                88,
            );
        }
        sources[1].forbid(
            committed.data_block as usize * BLOCK_SIZE + committed.data_offset as usize + 24,
            64,
        );
        let mut gate = UndoValidationCursor::new();
        gate.admit_committed(inv[1].scope, event(&b, 8, committed))
            .unwrap();
        gate.seal_committed().unwrap();
        drain(&mut gate, &reader, &inv, &sources, budget).unwrap();
        gate.finish().unwrap();
    }
}
#[test]
fn required_pending_and_committed_retained_headers_match_old_validation_and_never_read_payload() {
    let (_d, mut r) = fixture("required");
    let pending = append_undo(&mut r, 7, 55, 2, 1, false);
    let inv = inventories(&[&r]);
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&r]);
        sources[0].forbid(
            pending.data_block as usize * BLOCK_SIZE + pending.data_offset as usize + 24,
            64,
        );
        let mut gate = UndoValidationCursor::new();
        gate.seal_committed().unwrap();
        drain(&mut gate, &reader, &inv, &sources, budget).unwrap();
        gate.finish().unwrap();
    }
    let at = pending.data_block as usize * BLOCK_SIZE + pending.data_offset as usize;
    let mut header = TxDataRecordHeader::from_bytes(r.view().read(at, 24).unwrap()).unwrap();
    header.kind = 0;
    r.write(at, &header.as_bytes()).unwrap();
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&r]);
        let mut gate = UndoValidationCursor::new();
        gate.seal_committed().unwrap();
        assert!(drain(&mut gate, &reader, &inv, &sources, budget).is_err());
        assert!(gate.finish().is_err());
    }
}
#[test]
fn same_generation_wrong_kind_committed_undo_rejects_and_obsolete_reused_body_is_allowed() {
    let (_d, mut r) = fixture("committed");
    let committed = append_undo(&mut r, 7, 55, 2, 1, true);
    let inv = inventories(&[&r]);
    let mut meta = r.view().block_meta(committed.data_block).unwrap();
    // Durable allocation observation, not the cached metadata table.
    let region =
        super::super::super::durable_log::RegionHeader::from_bytes(r.view().read(0, 48).unwrap())
            .unwrap();
    let at =
        region.block_table_start_block as usize * BLOCK_SIZE + committed.data_block as usize * 32;
    meta.kind = BlockKind::ObjectData as u8;
    r.write(at, &meta.as_bytes()).unwrap();
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&r]);
        let mut gate = UndoValidationCursor::new();
        gate.admit_committed(inv[0].scope, event(&r, 7, committed))
            .unwrap();
        gate.seal_committed().unwrap();
        assert!(drain(&mut gate, &reader, &inv, &sources, budget).is_err());
    }
    meta.generation += 1;
    r.write(at, &meta.as_bytes()).unwrap();
    // This isolated header gate is exercised after complete raw admission;
    // rebuilding the physical inventory from stale cached metadata is omitted.
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&r]);
        sources[0].forbid(
            committed.data_block as usize * BLOCK_SIZE + committed.data_offset as usize,
            88,
        );
        let mut gate = UndoValidationCursor::new();
        gate.admit_committed(inv[0].scope, event(&r, 7, committed))
            .unwrap();
        gate.seal_committed().unwrap();
        drain(&mut gate, &reader, &inv, &sources, budget).unwrap();
        gate.finish().unwrap();
    }
}
#[test]
fn finish_requires_complete_sealed_undo_gate() {
    assert!(UndoValidationCursor::new().finish().is_err());
    let mut gate = UndoValidationCursor::new();
    gate.seal_committed().unwrap();
    assert!(gate.finish().is_err());
}

#[test]
fn no_control_reserved_stream_keeps_generic_undo_validation_gate() {
    let (_d, mut r) = fixture("reserved");
    let pending = append_undo(&mut r, 0x1fff_fffe, 55, 2, 1, false);
    let at = pending.data_block as usize * BLOCK_SIZE + pending.data_offset as usize;
    let mut header = TxDataRecordHeader::from_bytes(r.view().read(at, 24).unwrap()).unwrap();
    header.kind = 0;
    r.write(at, &header.as_bytes()).unwrap();
    let inv = inventories(&[&r]);
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&r]);
        let mut gate = UndoValidationCursor::new();
        gate.seal_committed().unwrap();
        assert!(drain(&mut gate, &reader, &inv, &sources, budget).is_err());
    }
}
