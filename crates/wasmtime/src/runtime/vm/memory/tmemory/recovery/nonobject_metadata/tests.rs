use super::super::control::{GC_CARRIER_STREAM, GC_CONTROL_STREAM};
use super::*;
use crate::runtime::transaction::persist::gc_control::*;
use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;
use crate::runtime::vm::memory::tmemory::recovery::test_support;

fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let dir = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("nonobject"), 128).unwrap();
    (dir, region)
}
fn global(index: u32) -> u64 {
    ((PackedGranuleDomain::TGlobal as u64) << 60) | u64::from(index)
}
fn append_entry(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    mut entry: TxLogEntry,
) -> u32 {
    entry.seal_crc32();
    let cursor = region.stream_cursor(stream);
    let block = region.append_log_entry(cursor, entry).unwrap();
    region.flush_log_block(block).unwrap();
    region.fence().unwrap();
    block
}
fn publication(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    logical: u64,
    version: u32,
    txid: u32,
    payload: &[u8],
) -> TxLogEntry {
    let record = TMemory::encode_publication_data_record(
        logical,
        version,
        packed_granule_domain(logical).unwrap() as u16,
        0,
        payload,
    )
    .unwrap();
    let data = region.stream_cursor(0x4000_0000 | stream);
    let location = region.append_data_record(data, &record).unwrap();
    region.flush_data_chunk(location.chunk_start_block).unwrap();
    region.fence().unwrap();
    let mut entry = TxLogEntry::new(
        logical,
        version,
        (txid << 1) | 1,
        location.data_block,
        location.data_offset,
    );
    entry.set_role(TxLogEntryRole::TObjectPub);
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
    append_entry(region, stream, entry);
    entry
}
// This module tests root-fact decoding, not object liveness. Non-null root
// frames use explicitly data-only targets and never publish object LPs.
fn framing_only_root_publication(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    logical: u64,
    version: u32,
    txid: u32,
    raw: u64,
) -> TxLogEntry {
    let slots = test_support::framing_only_root_slots(region, &[raw.checked_sub(1)]).unwrap();
    publication(region, stream, logical, version, txid, &slots)
}
fn missing(region: &mut FileBackedMemoryBlockRegion, logical: u64, version: u32, txid: u32) {
    let mut entry = TxLogEntry::new(logical, version, (txid << 1) | 1, 127, 0);
    entry.set_role(TxLogEntryRole::TObjectPub);
    append_entry(region, 7, entry);
}
fn scan(
    builder: &mut NonobjectMetadata,
    region: &FileBackedMemoryBlockRegion,
    index: u32,
    bundle: Option<&ValidatedControlBundle>,
) -> Result<()> {
    let inventory = PhysicalInventory::scan(&region.view(), index)?;
    builder.scan_region(&region.view(), index, &inventory, bundle)
}
fn materialize(
    builder: NonobjectMetadata,
    region: &FileBackedMemoryBlockRegion,
) -> Result<NonobjectFacts> {
    builder
        .finish()?
        .materialize(&GcPageReader::from_region_view(&region.view())?)
}
#[test]
fn distinct_final_lps_at_same_pointer_conflict_even_below_newer_root() {
    let (_dir, mut region) = fixture();
    let mut first = publication(&mut region, 7, global(3), 1, 1, &test_support::null_root());
    framing_only_root_publication(&mut region, 7, global(3), 2, 2, 42);
    first.tx_meta = (3 << 1) | 1;
    append_entry(&mut region, 7, first);
    let mut metadata = NonobjectMetadata::new();
    assert!(scan(&mut metadata, &region, 0, None).is_err());
    assert!(metadata.finish().is_err());
}

#[test]
fn changed_regional_suffix_observation_disables_reuse() -> Result<()> {
    let (_directory, mut region) = fixture();
    framing_only_root_publication(&mut region, 7, global(3), 1, 1, 10);
    let incarnation = region.storage_incarnation()?;
    let scope = ControlScope {
        incarnation_high: incarnation.high,
        incarnation_low: incarnation.low,
        region: 0,
    };
    let mut metadata = NonobjectMetadata::new();
    scan(&mut metadata, &region, 0, None)?;
    let first = metadata.observed_suffix(scope, None, 7).flatten().unwrap();
    assert_eq!(first.final_txid, 1);
    let newest_id = 42u64;
    // Nullable table roots encode object n as n + 1.
    framing_only_root_publication(&mut region, 7, global(3), 2, 2, newest_id + 1);
    scan(&mut metadata, &region, 0, None)?;
    assert!(metadata.observed_suffix(scope, None, 7).is_none());
    let facts = materialize(metadata, &region)?;
    assert_eq!(facts.roots.len(), 1);
    assert_eq!(facts.roots[0].version, 2);
    assert_eq!(facts.roots[0].roots, vec![newest_id]);
    Ok(())
}

#[test]
fn distinct_ordinals_in_same_transaction_are_not_duplicate_replay() {
    let (_dir, mut region) = fixture();
    let first = publication(&mut region, 8, global(3), 1, 1, &test_support::null_root());
    // Same pointer twice in one different stream/transaction, both committed
    // by its final LP. The ordinal and entry position distinguish publications.
    let mut entry = first;
    entry.tx_meta = 2 << 1;
    append_entry(&mut region, 7, entry);
    entry.tx_meta |= 1;
    append_entry(&mut region, 7, entry);
    let mut metadata = NonobjectMetadata::new();
    assert!(scan(&mut metadata, &region, 0, None).is_err());
}
#[test]
fn exact_metadata_rescan_is_idempotent_and_empty_root_survives() {
    let (_dir, mut region) = fixture();
    framing_only_root_publication(&mut region, 7, global(3), 1, 1, 42);
    publication(&mut region, 7, global(3), 2, 2, &test_support::null_root());
    let mut metadata = NonobjectMetadata::new();
    scan(&mut metadata, &region, 0, None).unwrap();
    scan(&mut metadata, &region, 0, None).unwrap();
    let facts = materialize(metadata, &region).unwrap();
    assert_eq!(
        facts.roots,
        vec![RecoveredNonobjectRoot {
            logical_id: global(3),
            key: PersistentRootKey::Global {
                instance: None,
                global_index: 3
            },
            version: 2,
            roots: vec![]
        }]
    );
}
#[test]
fn global_reduction_skips_missing_root_in_other_region_before_any_body_read() {
    let (_a, mut newest) = fixture();
    let (_b, mut old) = fixture();
    publication(&mut newest, 7, global(3), 2, 1, &test_support::null_root());
    missing(&mut old, global(3), 1, 1);
    let mut metadata = NonobjectMetadata::new();
    scan(&mut metadata, &old, 1, None).unwrap();
    scan(&mut metadata, &newest, 0, None).unwrap();
    assert!(
        materialize(metadata, &newest).unwrap().roots[0]
            .roots
            .is_empty()
    );
}
#[test]
fn older_cross_region_equal_version_conflict_is_not_hidden_by_newer_version() {
    let (_a, mut a) = fixture();
    let (_b, mut b) = fixture();
    publication(&mut a, 7, global(3), 1, 1, &test_support::null_root());
    publication(&mut a, 7, global(3), 3, 2, &test_support::null_root());
    publication(&mut b, 7, global(3), 1, 1, &test_support::null_root());
    let mut metadata = NonobjectMetadata::new();
    scan(&mut metadata, &a, 0, None).unwrap();
    assert!(scan(&mut metadata, &b, 1, None).is_err());
}
#[test]
fn selected_missing_or_malformed_root_errors_without_older_fallback() {
    for malformed in [false, true] {
        let (_dir, mut region) = fixture();
        framing_only_root_publication(&mut region, 7, global(3), 1, 1, 42);
        if malformed {
            publication(&mut region, 7, global(3), 2, 2, &[0; 24]);
        } else {
            missing(&mut region, global(3), 2, 2);
        }
        let mut metadata = NonobjectMetadata::new();
        scan(&mut metadata, &region, 0, None).unwrap();
        assert!(materialize(metadata, &region).is_err());
    }
}
#[test]
fn malformed_obsolete_root_is_never_decoded() {
    let (_dir, mut region) = fixture();
    publication(&mut region, 7, global(3), 1, 1, &[0; 24]);
    publication(&mut region, 7, global(3), 2, 2, &test_support::null_root());
    let mut metadata = NonobjectMetadata::new();
    scan(&mut metadata, &region, 0, None).unwrap();
    assert!(
        materialize(metadata, &region).unwrap().roots[0]
            .roots
            .is_empty()
    );
}
#[test]
fn size_keys_keep_instance_and_memory_identity_and_reduce_versions() {
    let (_dir, mut region) = fixture();
    let one = crate::runtime::vm::pack_tmemory_size_logical_id(Some(2), 3).unwrap();
    let two = crate::runtime::vm::pack_tmemory_size_logical_id(Some(3), 3).unwrap();
    missing(&mut region, one, 1, 1);
    publication(&mut region, 7, one, 2, 2, &8u64.to_le_bytes());
    publication(&mut region, 7, two, 1, 3, &16u64.to_le_bytes());
    let mut metadata = NonobjectMetadata::new();
    scan(&mut metadata, &region, 0, None).unwrap();
    let facts = materialize(metadata, &region).unwrap();
    assert_eq!(facts.sizes.len(), 2);
    assert_eq!(
        (
            facts.sizes[0].owner_instance,
            facts.sizes[0].memory_index,
            facts.sizes[0].version,
            facts.sizes[0].new_pages
        ),
        (Some(2), 3, 2, 8)
    );
}
fn append_gc(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    txid: u32,
    epoch: u64,
    seq: u64,
    payload: Vec<u8>,
) {
    let raw = RecoveredGcRecord {
        stream_id: stream,
        txid,
        epoch,
        sequence: seq,
        payload,
    }
    .encode()
    .unwrap();
    let cursor = region.stream_cursor(0x4000_0000 | stream);
    let location = region.append_data_record(cursor, &raw).unwrap();
    region.flush_data_chunk(location.chunk_start_block).unwrap();
    region.fence().unwrap();
    let mut entry = TxLogEntry::new(
        epoch,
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
    append_entry(region, stream, entry);
}
fn seal_root(
    region: &mut FileBackedMemoryBlockRegion,
    cut: ControlCut,
) -> Arc<ValidatedControlBundle> {
    let scope = cut.scope;
    let genesis = |stream| CapturedStream {
        scope,
        stream,
        state: CapturedStreamState::GenesisRetained {
            first_log: None,
            next_log_sequence: 0,
            next_object_data_sequence: 0,
            next_undo_data_sequence: 0,
        },
    };
    let id = ControlBatchId {
        scope,
        serial: 2,
        nonce: 7,
    };
    let payloads = vec![
        ControlPayload::CaptureContract(CaptureContract {
            regions: vec![scope],
            streams: vec![
                CapturedStream {
                    scope,
                    stream: 7,
                    state: CapturedStreamState::Closed(cut),
                },
                genesis(GC_CARRIER_STREAM),
                genesis(GC_CONTROL_STREAM),
            ],
            dependencies: CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
        }),
        ControlPayload::Floors(ControlFloors {
            forgotten_application_commits: 0,
            scope,
            next_object_id: 100,
            next_stream_id: 8,
            next_copy_serial: 1,
            next_control_serial: 3,
            next_attempt_nonce: 8,
            next_gc_epoch: 1,
            application_commits: 1,
        }),
        ControlPayload::Global {
            instance: None,
            index: 3,
            version: 1,
            roots: vec![],
        },
    ];
    let mut batch = ControlBatchAccumulator::new(id).unwrap();
    for (i, payload) in payloads.into_iter().enumerate() {
        let carrier = ControlCarrier {
            id,
            ordinal: i as u64 + 1,
            payload,
        };
        append_gc(
            region,
            GC_CARRIER_STREAM,
            i as u32 + 1,
            id.nonce,
            carrier.ordinal,
            carrier.encode().unwrap(),
        );
        batch.push(carrier).unwrap();
    }
    let envelope = batch.finish().unwrap().0;
    append_gc(
        region,
        GC_CONTROL_STREAM,
        1,
        id.serial,
        id.serial,
        envelope.encode().unwrap(),
    );
    let bundle = Arc::new(
        ValidatedControlBundle::read_selected(
            &GcPageReader::from_region_view(&region.view()).unwrap(),
            0,
        )
        .unwrap()
        .unwrap(),
    );
    let policy = region.prepare_append_policy(bundle.clone(), 0).unwrap();
    region.install_append_policy(policy).unwrap();
    region.refresh_from_image().unwrap();
    bundle
}
#[test]
fn covered_ordinary_is_excluded_but_same_value_uncovered_equal_version_conflicts() {
    let (_dir, mut region) = fixture();
    publication(&mut region, 7, global(3), 1, 1, &test_support::null_root());
    let inventory = PhysicalInventory::scan(&region.view(), 0).unwrap();
    let (boundary, commits) = inventory.untrimmed_boundary(&region.view(), 7).unwrap();
    let boundary = boundary.unwrap();
    let closed = ControlLogPosition {
        block: boundary.log_block,
        generation: boundary.log_generation,
        sequence: boundary.block_sequence,
        entry: boundary.next_entry,
    };
    let cut = ControlCut {
        scope: inventory.scope,
        stream: 7,
        closed,
        final_txid: boundary.final_txid,
        application_commits: commits,
        next_object_data_sequence: inventory.streams[&7].next_object_sequence,
        next_undo_data_sequence: 0,
        resume: ControlResume::RetainedBoundary(closed),
    };
    let bundle = seal_root(&mut region, cut);
    let mut metadata = NonobjectMetadata::new();
    metadata.include_carried(&bundle).unwrap();
    scan(&mut metadata, &region, 0, Some(&bundle)).unwrap();
    assert!(
        materialize(metadata, &region).unwrap().roots[0]
            .roots
            .is_empty()
    );
    publication(&mut region, 7, global(3), 1, 2, &test_support::null_root());
    // A recovery session validates one stable physical snapshot. Reconstruct
    // the bundle after the append before testing both conflict insertion orders.
    let bundle = ValidatedControlBundle::read_selected(
        &GcPageReader::from_region_view(&region.view()).unwrap(),
        0,
    )
    .unwrap()
    .unwrap();
    for carried_first in [false, true] {
        let mut metadata = NonobjectMetadata::new();
        if carried_first {
            metadata.include_carried(&bundle).unwrap();
            assert!(scan(&mut metadata, &region, 0, Some(&bundle)).is_err());
        } else {
            scan(&mut metadata, &region, 0, Some(&bundle)).unwrap();
            assert!(metadata.include_carried(&bundle).is_err());
        }
        assert!(metadata.finish().is_err());
    }
}
#[test]
fn scope_mismatch_poisoning_and_provisional_nonpublication() {
    let (_dir, mut region) = fixture();
    let mut entry = TxLogEntry::new(global(3), 1, 2, 127, 0);
    entry.set_role(TxLogEntryRole::TObjectPub);
    append_entry(&mut region, 7, entry);
    let inventory = PhysicalInventory::scan(&region.view(), 0).unwrap();
    let mut metadata = NonobjectMetadata::new();
    scan(&mut metadata, &region, 0, None).unwrap();
    assert!(materialize(metadata, &region).unwrap().roots.is_empty());
    let mut metadata = NonobjectMetadata::new();
    assert!(
        metadata
            .scan_region(&region.view(), 1, &inventory, None)
            .is_err()
    );
    assert!(metadata.finish().is_err());
}

#[test]
fn append_preserves_older_conflicts_after_local_selection() {
    let (_a, mut a) = fixture();
    let (_b, mut b) = fixture();
    publication(&mut a, 7, global(3), 1, 1, &test_support::null_root());
    publication(&mut a, 7, global(3), 2, 2, &test_support::null_root());
    publication(&mut b, 7, global(3), 1, 1, &test_support::null_root());
    let mut first = NonobjectMetadata::new();
    scan(&mut first, &a, 0, None).unwrap();
    let facts = first
        .selected()
        .unwrap()
        .materialize_region(&a.view(), 0)
        .unwrap();
    assert_eq!(facts.roots[0].version, 2);
    let mut second = NonobjectMetadata::new();
    scan(&mut second, &b, 1, None).unwrap();
    assert!(first.append(second).is_err());
    assert!(first.selected().is_err());
    assert!(first.finish().is_err());
}
#[test]
fn direct_view_rejects_foreign_selected_region_but_global_selection_discards_old_missing() {
    let (_a, mut a) = fixture();
    let (_b, mut b) = fixture();
    publication(&mut a, 7, global(3), 2, 1, &test_support::null_root());
    missing(&mut b, global(3), 1, 1);
    let mut first = NonobjectMetadata::new();
    scan(&mut first, &a, 0, None).unwrap();
    assert!(
        first
            .selected()
            .unwrap()
            .materialize_region(&a.view(), 1)
            .is_err()
    );
    let mut second = NonobjectMetadata::new();
    scan(&mut second, &b, 1, None).unwrap();
    first.append(second).unwrap();
    assert!(
        first
            .finish()
            .unwrap()
            .materialize_region(&a.view(), 0)
            .unwrap()
            .roots[0]
            .roots
            .is_empty()
    );
}
#[test]
fn volatile_view_untrimmed_scan_materializes_without_mapped_backend() {
    let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
    let logical = global(3);
    let record = TMemory::encode_publication_data_record(
        logical,
        1,
        PackedGranuleDomain::TGlobal as u16,
        0,
        &test_support::null_root(),
    )
    .unwrap();
    let data = region.stream_cursor(0x4000_0007);
    let location = region.append_data_record(data, &record).unwrap();
    let mut entry = TxLogEntry::new(logical, 1, 3, location.data_block, location.data_offset);
    entry.set_role(TxLogEntryRole::TObjectPub);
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
    let stream = region.stream_cursor(7);
    region.append_log_entry(stream, entry).unwrap();
    let streams = discover_streams(&region.view()).unwrap();
    let mut metadata = NonobjectMetadata::new();
    metadata
        .scan_untrimmed_streams(&region.view(), 0, &streams)
        .unwrap();
    let facts = metadata
        .finish()
        .unwrap()
        .materialize_region(&region.view(), 0)
        .unwrap();
    assert_eq!(facts.roots[0].logical_id, logical);
    assert!(facts.roots[0].roots.is_empty());
}

#[test]
fn mapped_backend_route_requires_only_selected_regions_and_exact_incarnation() {
    let (_a, mut a) = fixture();
    let (_b, mut b) = fixture();
    publication(&mut a, 7, global(3), 1, 1, &test_support::null_root());
    publication(&mut b, 7, global(4), 1, 1, &test_support::null_root());
    let mut metadata = NonobjectMetadata::new();
    scan(&mut metadata, &a, 0, None).unwrap();
    scan(&mut metadata, &b, 1, None).unwrap();
    let mut backends = BTreeMap::new();
    assert!(
        metadata
            .selected()
            .unwrap()
            .materialize_backends(&backends)
            .is_err()
    );
    backends.insert(0, MappedGcReadBackend::from_view(&a.view()).unwrap());
    backends.insert(1, MappedGcReadBackend::from_view(&a.view()).unwrap());
    assert!(
        metadata
            .selected()
            .unwrap()
            .materialize_backends(&backends)
            .is_err()
    );
    backends.insert(1, MappedGcReadBackend::from_view(&b.view()).unwrap());
    assert_eq!(
        metadata
            .finish()
            .unwrap()
            .materialize_backends(&backends)
            .unwrap()
            .roots
            .len(),
        2
    );
    assert!(
        NonobjectMetadata::new()
            .finish()
            .unwrap()
            .materialize_backends(&BTreeMap::new())
            .unwrap()
            .roots
            .is_empty()
    );
}

fn seal_initial_root(region: &mut FileBackedMemoryBlockRegion) {
    publication(region, 7, global(3), 1, 1, &test_support::null_root());
    let inventory = PhysicalInventory::scan(&region.view(), 0).unwrap();
    let (boundary, commits) = inventory.untrimmed_boundary(&region.view(), 7).unwrap();
    let boundary = boundary.unwrap();
    let closed = ControlLogPosition {
        block: boundary.log_block,
        generation: boundary.log_generation,
        sequence: boundary.block_sequence,
        entry: boundary.next_entry,
    };
    seal_root(
        region,
        ControlCut {
            scope: inventory.scope,
            stream: 7,
            closed,
            final_txid: boundary.final_txid,
            application_commits: commits,
            next_object_data_sequence: inventory.streams[&7].next_object_sequence,
            next_undo_data_sequence: 0,
            resume: ControlResume::RetainedBoundary(closed),
        },
    );
}

#[test]
fn born_stream_roots_and_sizes_join_carried_metadata_after_file_reopen() {
    let (dir, mut region) = fixture();
    seal_initial_root(&mut region);
    framing_only_root_publication(&mut region, 8, global(3), 2, 1, 43);
    let size = crate::runtime::vm::pack_tmemory_size_logical_id(Some(2), 3).unwrap();
    publication(&mut region, 9, size, 3, 1, &16u64.to_le_bytes());
    drop(region);
    let region = FileBackedMemoryBlockRegion::open_for_test(&dir.path().join("nonobject")).unwrap();
    let bundle = ValidatedControlBundle::read_selected(
        &GcPageReader::from_region_view(&region.view()).unwrap(),
        0,
    )
    .unwrap()
    .unwrap();
    let mut metadata = NonobjectMetadata::new();
    metadata.include_carried(&bundle).unwrap();
    scan(&mut metadata, &region, 0, Some(&bundle)).unwrap();
    let facts = materialize(metadata, &region).unwrap();
    assert_eq!(facts.roots.len(), 1);
    assert_eq!(facts.roots[0].version, 2);
    assert_eq!(facts.roots[0].roots, vec![42]);
    assert_eq!(facts.sizes.len(), 1);
    assert_eq!(
        (
            facts.sizes[0].owner_instance,
            facts.sizes[0].memory_index,
            facts.sizes[0].version,
            facts.sizes[0].new_pages
        ),
        (Some(2), 3, 3, 16)
    );
}

#[test]
fn born_stream_nonobject_rejects_truncated_inventory_instead_of_omitting_values() {
    let (_dir, mut region) = fixture();
    seal_initial_root(&mut region);
    framing_only_root_publication(&mut region, 8, global(3), 2, 1, 42);
    let bundle = ValidatedControlBundle::read_selected(
        &GcPageReader::from_region_view(&region.view()).unwrap(),
        0,
    )
    .unwrap()
    .unwrap();
    let mut inventory = PhysicalInventory::scan(&region.view(), 0).unwrap();
    inventory.streams.remove(&8).unwrap();
    let mut metadata = NonobjectMetadata::new();
    metadata.include_carried(&bundle).unwrap();
    let error = metadata
        .scan_region(&region.view(), 0, &inventory, Some(&bundle))
        .unwrap_err();
    assert!(error.to_string().contains("inventory"));
    assert!(metadata.finish().is_err());
}

#[test]
fn born_stream_equal_version_root_conflicts_with_carried_root() {
    let (_dir, mut region) = fixture();
    seal_initial_root(&mut region);
    publication(&mut region, 8, global(3), 1, 1, &test_support::null_root());
    let bundle = ValidatedControlBundle::read_selected(
        &GcPageReader::from_region_view(&region.view()).unwrap(),
        0,
    )
    .unwrap()
    .unwrap();
    for carried_first in [false, true] {
        let mut metadata = NonobjectMetadata::new();
        if carried_first {
            metadata.include_carried(&bundle).unwrap();
            assert!(scan(&mut metadata, &region, 0, Some(&bundle)).is_err());
        } else {
            scan(&mut metadata, &region, 0, Some(&bundle)).unwrap();
            assert!(metadata.include_carried(&bundle).is_err());
        }
        assert!(metadata.finish().is_err());
    }
}

#[path = "validation/tests.rs"]
mod staged_validation;
