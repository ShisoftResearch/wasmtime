//! Persisted-image retirement cuts test the forgetting reader/writer preflight.
//! Parent's physical retirement integration owns exercising the actual retire API.
use super::*;
use crate::runtime::transaction::TransactionRegionRuntime;
use crate::runtime::vm::block_region::{CaptureBarrier, GcBlockMeta, PersistentGcRegion};

fn seed_absence_authority() -> (tempfile::TempDir, FileBackedMemoryBlockRegion, u32) {
    let (dir, mut region) = fixture();
    // A real final LP exists. Its object is deliberately unreachable under the
    // replacement's empty roots; no original body is needed by selected replay.
    let logical =
        crate::runtime::transaction::persistent_root_logical_id(PersistentRootKey::Global {
            instance: Some(2),
            global_index: 3,
        })
        .unwrap();
    let bytes = TMemory::encode_publication_data_record(
        logical,
        1,
        packed_granule_domain(logical).unwrap() as u16,
        0,
        &0u64.to_le_bytes(),
    )
    .unwrap();
    let data = region.stream_cursor(0x4000_0007);
    let at = region.append_data_record(data, &bytes).unwrap();
    region.flush_data_chunk(at.chunk_start_block).unwrap();
    region.fence().unwrap();
    let mut entry = TxLogEntry::new(logical, 1, 3, at.data_block, at.data_offset);
    entry
        .set_data_block_generation(region.view().block_meta(at.data_block).unwrap().generation)
        .unwrap();
    entry.seal_crc32();
    let cursor = region.stream_cursor(7);
    let log = region.append_log_entry(cursor, entry).unwrap();
    region.flush_log_block(log).unwrap();
    region.fence().unwrap();
    let mut values = payloads(&region);
    if let ControlPayload::CaptureContract(c) = &mut values[0] {
        c.dependencies = CaptureDependencyPolicy::RetainImmutableLayouts;
        c.streams[0].state = CapturedStreamState::Closed(ControlCut {
            scope: c.regions[0],
            stream: 7,
            closed: ControlLogPosition {
                block: log,
                generation: region.view().block_meta(log).unwrap().generation,
                sequence: 0,
                entry: 1,
            },
            final_txid: 1,
            application_commits: 1,
            next_object_data_sequence: 1,
            next_undo_data_sequence: 0,
            resume: ControlResume::FullyRetiredEmpty {
                next_log_sequence: 1,
            },
        });
    }
    if let ControlPayload::Floors(f) = &mut values[1] {
        f.application_commits = 1;
    }
    publish(&mut region, values);
    (dir, region, log)
}
fn persist_absence(region: &mut FileBackedMemoryBlockRegion, keep_retired: Option<u32>) {
    let blocks = region.view().num_blocks();
    for b in 0..blocks {
        let meta = region.gc_block_meta(b as u32).unwrap();
        if meta.is_active_or_sealed().unwrap() && meta.owner_thread & 0x3fff_ffff == 7 {
            let next = if keep_retired == Some(b as u32) {
                let mut m = meta;
                m.state = 3;
                m
            } else {
                GcBlockMeta::free()
            };
            region.gc_write_block_meta(b, next).unwrap();
            region.gc_flush_block_meta_range(b, 1).unwrap();
        }
    }
    region.gc_fence().unwrap();
}
fn prepare(region: &mut FileBackedMemoryBlockRegion) -> Arc<ValidatedControlBundle> {
    let bundle = Arc::new(read(region).unwrap().unwrap());
    let policy = region.prepare_append_policy(bundle.clone(), 0).unwrap();
    region.install_append_policy(policy).unwrap();
    bundle
}
#[test]
fn forgetting_transfers_commit_count_without_fake_stream_key() {
    let (_dir, mut region, _) = seed_absence_authority();
    persist_absence(&mut region, None);
    let prior = prepare(&mut region);
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let runtime = TransactionRegionRuntime::new_for_test();
    // Restore the actual selected floor before acquiring GC admission, as the
    // production open path does. This scalar grants no forgetting authority.
    runtime
        .restore_durable_stream_allocator(Some(prior.birth_floor()), [7])
        .unwrap();
    let permit = runtime.begin_persistent_gc().unwrap();
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader).unwrap();
    let witness = StreamForgettingWitness::read(&barrier, &reader, 0).unwrap();
    let (next, floors) = witness.project(&prior).unwrap();
    assert!(!next.streams.iter().any(|s| s.stream == 7));
    assert_eq!(floors[0].forgotten_application_commits, 1);
    assert_eq!(floors[0].application_commits, 1);
    assert!(prior.validate_transition(&next, &floors).is_err());
    prior
        .validate_transition_forgetting(&reader, &next, &floors, &witness)
        .unwrap();
    let mut bad = floors.clone();
    bad[0].forgotten_application_commits = 0;
    assert!(
        prior
            .validate_transition_forgetting(&reader, &next, &bad, &witness)
            .is_err()
    );
}
#[test]
fn forgetting_retains_name_until_last_active_or_retired_cell_is_gone() {
    for retired in [false, true] {
        let (_dir, mut region, log) = seed_absence_authority();
        if retired {
            persist_absence(&mut region, Some(log));
        }
        let prior = prepare(&mut region);
        let reader = GcPageReader::from_region_view(&region.view()).unwrap();
        let runtime = TransactionRegionRuntime::new_for_test();
        // Restore the actual selected floor before acquiring GC admission, as the
        // production open path does. This scalar grants no forgetting authority.
        runtime
            .restore_durable_stream_allocator(Some(prior.birth_floor()), [7])
            .unwrap();
        let permit = runtime.begin_persistent_gc().unwrap();
        let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader).unwrap();
        let witness = StreamForgettingWitness::read(&barrier, &reader, 0).unwrap();
        let (next, floors) = witness.project(&prior).unwrap();
        assert!(next.streams.iter().any(|s| s.stream == 7));
        assert_eq!(floors[0].forgotten_application_commits, 0);
    }
}
#[test]
fn forgetting_requires_prior_absence_permission_not_physical_absence_alone() {
    let (_dir, mut region) = fixture();
    let values = payloads(&region);
    publish(&mut region, values);
    let prior = prepare(&mut region);
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let runtime = TransactionRegionRuntime::new_for_test();
    // Restore the actual selected floor before acquiring GC admission, as the
    // production open path does. This scalar grants no forgetting authority.
    runtime
        .restore_durable_stream_allocator(Some(prior.birth_floor()), [7])
        .unwrap();
    let permit = runtime.begin_persistent_gc().unwrap();
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader).unwrap();
    // This prior mode still retains PGC, and GenesisNone grants no prefix
    // discharge. Neither absent headers nor a scalar floor replaces authority.
    assert!(StreamForgettingWitness::read(&barrier, &reader, 0).is_err());
    let mut next = prior.contract().clone();
    next.streams.retain(|s| s.stream != 7);
    let floors = prior.floors().cloned().collect::<Vec<_>>();
    assert!(prior.validate_transition(&next, &floors).is_err());
}
