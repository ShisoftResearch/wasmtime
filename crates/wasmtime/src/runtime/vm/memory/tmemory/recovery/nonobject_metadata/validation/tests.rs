//! Real mapped records/LPs feed the existing committed metadata scanner.
use super::super::validation::NonobjectValidationCursor;
use super::*;
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};
use crate::runtime::vm::block_region::PersistentGcRegion;
use crate::runtime::vm::pack_tmemory_size_logical_id;

fn null_slot() -> Vec<u8> {
    vec![0; ROOT_OBJECT_REF_BYTES]
}
fn reader(regions: &[&FileBackedMemoryBlockRegion]) -> GcPageReader {
    GcPageReader::from_region_views_for_test(&regions.iter().map(|r| r.view()).collect::<Vec<_>>())
        .unwrap()
}
fn feed(
    gate: &mut NonobjectValidationCursor,
    native: &FileBackedMemoryBlockRegion,
    region: u32,
    selected: Option<&ValidatedControlBundle>,
) -> Result<()> {
    let view = native.view();
    let inventory = PhysicalInventory::scan(&view, region)?;
    if let Some(bundle) = selected {
        for plan in bundle.replay_streams().filter(|p| {
            p.scope() == inventory.scope && closed_cuts::is_application_log_stream(p.stream())
        }) {
            if plan.is_discharged() {
                continue;
            }
            let empty = super::super::super::control::inventory::PhysicalStream::default();
            let index = inventory.streams.get(&plan.stream()).unwrap_or(&empty);
            let mut scan = plan.cursor(bundle, &view)?;
            scan_events(gate, region, &view, index, &mut scan)?;
        }
    } else {
        for (&stream, index) in &inventory.streams {
            if !closed_cuts::is_application_log_stream(stream)
                && !matches!(
                    stream,
                    0x1fff_fffe | crate::runtime::transaction::GC_COPY_STREAM
                )
            {
                continue;
            }
            let mut scan = CommittedStreamCursor::new(view.storage_incarnation()?, stream);
            scan_events(gate, region, &view, index, &mut scan)?;
        }
    }
    Ok(())
}
fn scan_events(
    gate: &mut NonobjectValidationCursor,
    region: u32,
    view: &BlockRegionBackendView<'_>,
    index: &dyn RecoveryLogIndex,
    scan: &mut CommittedStreamCursor,
) -> Result<()> {
    loop {
        let p = scan.step_ranged(
            view,
            index,
            ReadBudget { work: 1, bytes: 1 },
            &mut |event| gate.admit(region, event),
        )?;
        match p.status {
            ScanStatus::More => {}
            ScanStatus::Exhausted | ScanStatus::AwaitingCommit => return Ok(()),
        }
    }
}
fn drive(
    mut gate: NonobjectValidationCursor,
    reader: &GcPageReader,
    bytes: u64,
) -> Result<SourcePreparation> {
    gate.seal()?;
    let mut total = SourcePreparation::default();
    loop {
        let p = gate.step(reader, ReadBudget { bytes, work: 3 })?;
        assert!(p.bytes <= bytes && p.work <= 3);
        assert!(p.work > 0 || p.done);
        total.bytes += p.bytes;
        total.work += p.work;
        if p.done {
            total.done = true;
            gate.finish()?;
            return Ok(total);
        }
    }
}
fn sealed_root(native: &mut FileBackedMemoryBlockRegion) -> Arc<ValidatedControlBundle> {
    publication(native, 7, global(3), 1, 1, &null_slot());
    let inventory = PhysicalInventory::scan(&native.view(), 0).unwrap();
    let (last, commits) = inventory.untrimmed_boundary(&native.view(), 7).unwrap();
    let last = last.unwrap();
    let closed = ControlLogPosition {
        block: last.log_block,
        generation: last.log_generation,
        sequence: last.block_sequence,
        entry: last.next_entry,
    };
    seal_root(
        native,
        ControlCut {
            scope: inventory.scope,
            stream: 7,
            closed,
            final_txid: last.final_txid,
            application_commits: commits,
            next_object_data_sequence: inventory.streams[&7].next_object_sequence,
            next_undo_data_sequence: 0,
            resume: ControlResume::RetainedBoundary(closed),
        },
    )
}

#[test]
fn nonobject_gate_tiny_budgets_validate_large_table_and_exact_sizes() {
    let (_dir, mut native) = fixture();
    // Explicit fixture ABI: no instance, table 1, element 0. Validate it
    // through the crate-visible decoder and public coordinate projection.
    let table = ((PackedGranuleDomain::TTable as u64) << 60) | (1u64 << 28);
    let Some(PersistentRootKey::TableElement(key)) =
        persistent_root_key_from_logical_id(table).unwrap()
    else {
        panic!("table fixture did not decode as a table root")
    };
    assert_eq!(key.coordinates(), (None, 1, 0));
    assert_eq!(
        persistent_root_logical_id(PersistentRootKey::TableElement(key)).unwrap(),
        table
    );
    publication(
        &mut native,
        7,
        table,
        1,
        1,
        &vec![0; 4096 * ROOT_OBJECT_REF_BYTES],
    );
    publication(&mut native, 7, global(3), 1, 2, &null_slot());
    let size = pack_tmemory_size_logical_id(Some(2), 3).unwrap();
    publication(&mut native, 7, size, 1, 3, &17u64.to_le_bytes());
    for bytes in [1, 56, 4096] {
        let mut gate = NonobjectValidationCursor::new(None);
        feed(&mut gate, &native, 0, None).unwrap();
        let p = drive(gate, &reader(&[&native]), bytes).unwrap();
        assert!(p.work > 4096 && p.bytes >= 4096 * ROOT_OBJECT_REF_BYTES as u64);
    }
}

#[test]
fn nonobject_gate_all_version_cohort_conflicts_cannot_hide_behind_newer() {
    let (_a, mut a) = fixture();
    let (_b, mut b) = fixture();
    publication(&mut a, 7, global(3), 1, 1, &null_slot());
    publication(&mut a, 7, global(3), 2, 2, &null_slot());
    publication(&mut b, 7, global(3), 1, 1, &null_slot());
    let mut gate = NonobjectValidationCursor::new(None);
    feed(&mut gate, &a, 0, None).unwrap();
    assert!(feed(&mut gate, &b, 1, None).is_err());
    assert!(gate.seal().is_err());
    assert!(gate.finish().is_err());
}

#[test]
fn nonobject_gate_missing_superseded_allowed_missing_selected_refuses() {
    for selected_missing in [false, true] {
        let (_a, mut a) = fixture();
        let (_b, mut b) = fixture();
        missing(&mut a, global(3), 1, 1);
        if selected_missing {
            missing(&mut b, global(3), 2, 1);
        } else {
            publication(&mut b, 7, global(3), 2, 1, &null_slot());
        }
        let mut gate = NonobjectValidationCursor::new(None);
        feed(&mut gate, &a, 0, None).unwrap();
        feed(&mut gate, &b, 1, None).unwrap();
        assert_eq!(
            drive(gate, &reader(&[&a, &b]), 1).is_err(),
            selected_missing
        );
    }
}

#[test]
fn nonobject_gate_selected_root_size_framing_and_id_namespace_fail_closed() {
    for fault in 0..4 {
        let (_dir, mut native) = fixture();
        let (logical, payload) = match fault {
            0 => (global(3), vec![]),
            1 => (pack_tmemory_size_logical_id(None, 0).unwrap(), vec![0; 7]),
            2 => (
                ((PackedGranuleDomain::TTable as u64) << 60),
                vec![0; ROOT_OBJECT_REF_BYTES + 1],
            ),
            _ => {
                #[cfg(not(feature = "transaction-address-offset"))]
                let payload = ((1u64 << 60) + 1).to_le_bytes().to_vec();
                #[cfg(feature = "transaction-address-offset")]
                let payload = vec![0xff; 16];
                (global(3), payload)
            }
        };
        publication(&mut native, 7, logical, 1, 1, &payload);
        let mut gate = NonobjectValidationCursor::new(None);
        feed(&mut gate, &native, 0, None).unwrap();
        assert!(
            drive(gate, &reader(&[&native]), 1).is_err(),
            "fault {fault}"
        );
    }
}

#[test]
fn nonobject_gate_no_c_generic_headers_all_versions_and_missing_newest() {
    let logical = (PackedGranuleDomain::TTableSize as u64) << 60;
    for fault in 0..3 {
        let (_dir, mut native) = fixture();
        if fault == 0 {
            let old = publication(&mut native, 7, logical, 1, 1, &0u64.to_le_bytes());
            let at = old.data_block as usize * native.block_size() + old.data_offset as usize;
            native.write(at, &1u64.to_le_bytes()).unwrap();
        } else {
            missing(&mut native, logical, 1, 1);
        }
        if fault == 2 {
            missing(&mut native, logical, 2, 2);
        } else {
            publication(&mut native, 7, logical, 2, 2, &1u64.to_le_bytes());
        }
        let mut gate = NonobjectValidationCursor::new(None);
        feed(&mut gate, &native, 0, None).unwrap();
        assert_eq!(drive(gate, &reader(&[&native]), 56).is_err(), fault != 1);
    }
}

#[test]
fn nonobject_gate_generic_exact_pointer_replay_is_less_strict_than_typed_origin() {
    let (_dir, mut native) = fixture();
    let logical = (PackedGranuleDomain::TMemory as u64) << 60;
    let mut first = publication(&mut native, 7, logical, 1, 1, &0u64.to_le_bytes());
    first.tx_meta = 5;
    append_entry(&mut native, 7, first);
    let mut gate = NonobjectValidationCursor::new(None);
    feed(&mut gate, &native, 0, None).unwrap();
    drive(gate, &reader(&[&native]), 1).unwrap();
    let (_dir, mut typed) = fixture();
    let mut first = publication(&mut typed, 7, global(3), 1, 1, &null_slot());
    first.tx_meta = 5;
    append_entry(&mut typed, 7, first);
    let mut gate = NonobjectValidationCursor::new(None);
    assert!(feed(&mut gate, &typed, 0, None).is_err());
    assert!(gate.finish().is_err());
}

#[test]
fn nonobject_gate_modeled_regional_latest_tie_rejects_all_input_orders() {
    let (_a, mut a) = fixture();
    let (_b, mut b) = fixture();
    let (_c, mut c) = fixture();
    let logical = (PackedGranuleDomain::TMemory as u64) << 60;
    publication(&mut a, 7, logical, 1, 1, &0u64.to_le_bytes());
    publication(&mut b, 7, logical, 1, 1, &0u64.to_le_bytes());
    publication(&mut c, 7, logical, 2, 1, &0u64.to_le_bytes());
    let regions = [&a, &b, &c];
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let mut gate = NonobjectValidationCursor::new(None);
        for index in order {
            feed(&mut gate, regions[index], index as u32, None).unwrap();
        }
        assert!(
            drive(gate, &reader(&regions), 1).is_err(),
            "order {order:?}"
        );
    }
}

#[test]
fn nonobject_gate_reserved_roots_do_not_gain_typed_or_fallback_body_checks() {
    for stream in [0x1fff_fffe, crate::runtime::transaction::GC_COPY_STREAM] {
        let (_dir, mut native) = fixture();
        let mut entry = TxLogEntry::new(global(3), 1, 3, 127, 0);
        entry.set_role(TxLogEntryRole::TObjectPub);
        append_entry(&mut native, stream, entry);
        let mut gate = NonobjectValidationCursor::new(None);
        feed(&mut gate, &native, 0, None).unwrap();
        drive(gate, &reader(&[&native]), 1).unwrap();
    }
}

#[test]
fn nonobject_gate_carried_owner_reuse_and_equal_version_conflict() {
    let (_dir, mut native) = fixture();
    let bundle = sealed_root(&mut native);
    let mut gate = NonobjectValidationCursor::new(Some(bundle.clone()));
    feed(&mut gate, &native, 0, Some(&bundle)).unwrap();
    assert_eq!(drive(gate, &reader(&[&native]), 1).unwrap().bytes, 0);
    publication(&mut native, 8, global(3), 1, 1, &null_slot());
    publication(&mut native, 8, global(3), 2, 2, &null_slot());
    let bundle = Arc::new(
        ValidatedControlBundle::read_selected(&reader(&[&native]), 0)
            .unwrap()
            .unwrap(),
    );
    let mut gate = NonobjectValidationCursor::new(Some(bundle.clone()));
    feed(&mut gate, &native, 0, Some(&bundle)).unwrap();
    assert!(drive(gate, &reader(&[&native]), 1).is_err());
}

#[cfg(feature = "transaction-address-offset")]
#[test]
fn nonobject_gate_direct_root_checks_actual_target_prefix_without_whole_body_reads() {
    use crate::runtime::transaction::direct_address::{
        DIRECT_OBJECT_RECORD_FLAG, PersistentDirectRef,
    };
    use crate::runtime::transaction::{ObjectPayload, ObjectValue, encode_object_record_for_test};
    for fault in 0..8 {
        let (_dir, mut native) = fixture();
        let payload = ObjectPayload::Struct(vec![ObjectValue::I32(7)]);
        let mut object = encode_object_record_for_test(41, 1, 1, &payload).unwrap();
        let mut inner = TxObjectHeader::read_from_prefix(&object).unwrap();
        inner.flags |= DIRECT_OBJECT_RECORD_FLAG;
        match fault {
            2 => inner.object_id = 42,
            3 => inner.version = 2,
            4 => inner.flags &= !DIRECT_OBJECT_RECORD_FLAG,
            5 => inner.type_layout_id = 0,
            6 => inner.record_len += 8,
            7 => inner.kind = ObjectKind::Array as u16,
            _ => {}
        }
        let prefix = inner.as_bytes();
        object[..prefix.len()].copy_from_slice(&prefix);
        let logical =
            crate::runtime::vm::pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap();
        let outer = TMemory::encode_publication_data_record(
            logical,
            1,
            PackedGranuleDomain::TStruct as u16,
            if fault == 5 { 0 } else { 1 },
            &object,
        )
        .unwrap();
        let cursor = native.stream_cursor(0x4000_0009);
        let location = native.append_data_record(cursor, &outer).unwrap();
        native.flush_data_chunk(location.chunk_start_block).unwrap();
        native.fence().unwrap();
        let generation = native
            .view()
            .block_meta(location.data_block)
            .unwrap()
            .generation;
        let mut entry = TxLogEntry::new(logical, 1, 3, location.data_block, location.data_offset);
        entry.set_data_block_generation(generation).unwrap();
        entry.set_role(TxLogEntryRole::TObjectPub);
        append_entry(&mut native, 9, entry);
        let reference = PersistentDirectRef::new(
            location.data_block as u64 * BLOCK_SIZE as u64 + location.data_offset as u64,
            generation + u32::from(fault == 1),
        )
        .unwrap();
        let mut slot = reference.as_raw().to_le_bytes().to_vec();
        slot.extend_from_slice(&42u64.to_le_bytes());
        publication(&mut native, 7, global(3), 1, 1, &slot);
        let mut gate = NonobjectValidationCursor::new(None);
        feed(&mut gate, &native, 0, None).unwrap();
        let result = drive(gate, &reader(&[&native]), 1);
        assert_eq!(result.is_err(), fault != 0, "fault {fault}: {result:?}");
        if let Ok(p) = result {
            assert!(
                p.bytes < 4096,
                "root validation must read only the object prefix"
            );
        }
    }
}
