use super::*;
use crate::runtime::transaction::object_heap::encode_object_record_for_test;
use crate::runtime::transaction::region_runtime::{
    SourceRetirementOutcome, TransactionRegionRuntime,
};
use crate::runtime::transaction::state::{TransactionPersistentGcConfig, TransactionState};
use crate::runtime::transaction::type_layout::{PersistentTypeLayout, TraceSlotKind};
use crate::runtime::transaction::{ObjectId, ObjectPayload, ObjectTable, ObjectValue};
use crate::runtime::vm::block_region::{
    BLOCK_SIZE, FileBackedMemoryBlockRegion, PersistentGcRegion,
};
use std::path::Path;

fn whole_dead_file(path: &Path) -> (TxDurableLog, SourceKey) {
    drop(FileBackedMemoryBlockRegion::create_for_test(path, 96).unwrap());
    let mut log = TxDurableLog::open_file_backed(path).unwrap();
    log.ensure_type_layout(&PersistentTypeLayout::Array {
        id: TypeLayoutId::new(101).unwrap(),
        fingerprint: 101,
        element_size: 20,
        element_kind: TraceSlotKind::Scalar,
    })
    .unwrap();
    // Publish a genuinely large, correctly typed record. Direct reservations
    // allocate their own extent rather than reusing a preallocated empty tail.
    let payload = encode_object_record_for_test(
        1,
        1,
        101,
        &ObjectPayload::Array(vec![ObjectValue::I32(7); 16 * BLOCK_SIZE / 20 + 1]),
    )
    .unwrap();
    let len = payload.len() as u64;
    let publication =
        PendingPublication::persistent_object(PackedGranuleDomain::TArray, 1, 1, 101, payload)
            .unwrap();
    let marker =
        crate::runtime::transaction::persist::test_support::publish_raw_publications_for_test(
            &mut log,
            7,
            1,
            &[publication],
        )
        .unwrap()[0];
    let source = log
        .describe_gc_object_source(PersistentRecoveredRecordLocation {
            object_id: ObjectId { object_index: 1 },
            version: 1,
            data_block: marker.data_block,
            data_offset: marker.data_offset,
            record_len: len,
        })
        .unwrap();
    assert_eq!(source.chunk, marker.chunk_start_block);
    assert!(source.len as usize > 16 * BLOCK_SIZE);
    drop(log);
    let mut region = FileBackedMemoryBlockRegion::open_for_test(path).unwrap();
    let source_header = region.data_chunk_header(source.chunk).unwrap();
    assert_eq!(source_header.stream_id, 0x4000_0007);
    let next_sequence = source_header.chunk_seq.checked_add(1).unwrap();
    let tail = region
        .alloc_data_chunk(source_header.stream_id, next_sequence, 64)
        .unwrap();
    assert_ne!(tail, source.chunk);
    assert_eq!(
        region.data_chunk_header(tail).unwrap().chunk_seq,
        next_sequence
    );
    region.flush_data_chunk(tail).unwrap();
    region.fence().unwrap();
    let meta = region.view().block_meta(source.chunk).unwrap();
    assert_eq!(meta.chunk_blocks, 17);
    let key = SourceKey {
        incarnation_high: source.incarnation_high,
        incarnation_low: source.incarnation_low,
        region: 0,
        chunk: source.chunk,
        span_blocks: 17,
        generation: source.generation,
    };
    drop(region);
    (TxDurableLog::open_file_backed(path).unwrap(), key)
}

fn chunk_metadata(path: &Path, key: SourceKey) -> Vec<Vec<u8>> {
    let region = FileBackedMemoryBlockRegion::open_for_test(path).unwrap();
    (key.chunk..key.chunk + key.span_blocks)
        .map(|block| region.view().block_meta(block).unwrap().as_bytes().to_vec())
        .collect()
}

#[test]
fn whole_dead_standalone_pin_stalls_incremental_cursor_then_release_retires() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("pinned");
    let (mut log, key) = whole_dead_file(&path);
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let user = runtime.begin_user_transaction_region().unwrap();
    // A suffix guard and a different generation still overlap the retiring extent.
    let lease = runtime
        .acquire_source_lease(
            SourceKey {
                chunk: key.chunk + 16,
                span_blocks: 1,
                generation: key.generation + 1,
                ..key
            },
            &user,
        )
        .unwrap();
    let alias = lease.try_clone().unwrap();
    drop(user);
    runtime.set_durable_gc_pending(true).unwrap();
    let admission = runtime.begin_durable_gc_with_policy().unwrap();
    let authority = runtime
        .source_retirement_authority(admission.permit())
        .unwrap();
    let before = chunk_metadata(&path, key);
    let mut cursor = GcObjectRetirementCursor::default();
    loop {
        let report = log
            .retire_dead_object_chunks_step(&mut cursor, 1, &mut |_| Ok(false), &authority)
            .unwrap();
        assert!(report.work <= 1 && !report.done);
        if report.blocked {
            break;
        }
    }
    assert_eq!(chunk_metadata(&path, key), before);
    let stopped = (cursor.region, cursor.block, cursor.offset, cursor.done);
    drop(lease);
    let report = log
        .retire_dead_object_chunks_step(&mut cursor, 1, &mut |_| Ok(false), &authority)
        .unwrap();
    assert!(report.blocked && !report.done && report.retired_data_chunks.is_empty());
    assert_eq!(
        (cursor.region, cursor.block, cursor.offset, cursor.done),
        stopped
    );
    assert_eq!(
        runtime.source_lease_usage().unwrap().unwrap().live_intents,
        0
    );
    // Another mapping's refresh must keep the protected Active extent allocated.
    let mut refreshed = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    refreshed.refresh_from_image().unwrap();
    assert!(
        refreshed
            .view()
            .block_meta(key.chunk)
            .unwrap()
            .is_active_or_sealed()
            .unwrap()
    );
    drop(refreshed);
    assert_eq!(chunk_metadata(&path, key), before);
    drop(alias);
    let report = log
        .retire_dead_object_chunks_step(&mut cursor, 1, &mut |_| Ok(false), &authority)
        .unwrap();
    assert!(!report.blocked);
    assert_eq!(report.retired_data_chunks, vec![key.chunk]);
    let usage = runtime.source_lease_usage().unwrap().unwrap();
    assert_eq!(
        (
            usage.live_leases,
            usage.live_intents,
            usage.quarantined_intents
        ),
        (0, 0, 0)
    );
}

#[test]
fn whole_dead_full_collection_reports_incomplete_while_pinned_then_completes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state-pin");
    let (log, key) = whole_dead_file(&path);
    let runtime = TransactionRegionRuntime::default();
    runtime
        .observe_persistent_object_allocation_frontier(2)
        .unwrap();
    let mut state = TransactionState::default();
    state.set_shared_region_runtime(Some(runtime.clone()));
    state.durable_log = log;
    let mut objects = ObjectTable::default();
    objects.set_shared_region_runtime(Some(runtime.clone()));
    let user = runtime.begin_user_transaction_region().unwrap();
    let lease = runtime.acquire_source_lease(key, &user).unwrap();
    drop(user);
    // Keep a read-only view of the actual primary mapping. Opening another
    // native region can rebuild/repair allocator state and is rightly excluded
    // while the resumable capture owns this backing between GC calls.
    let reader = state.durable_log.gc_page_reader().unwrap();
    let snapshot_metadata = || {
        reader
            .with_region_view(key.region, |view| {
                let incarnation = view.storage_incarnation()?;
                assert_eq!(incarnation.high, key.incarnation_high);
                assert_eq!(incarnation.low, key.incarnation_low);
                (key.chunk..key.chunk + key.span_blocks)
                    .map(|block| Ok(view.block_meta(block)?.as_bytes().to_vec()))
                    .collect::<Result<Vec<_>>>()
            })
            .unwrap()
    };
    let before = snapshot_metadata();
    // No max_slices escape hatch: the state loop must yield on backpressure.
    let config = TransactionPersistentGcConfig::default();
    let first = state
        .durable_persistent_gc(
            &mut objects,
            vec![],
            config,
            &crate::runtime::transaction::TransactionConfig::default(),
        )
        .unwrap();
    assert!(!first.complete && !first.reclaimed_chunks.contains(&key.chunk));
    assert!(!state.gc_maintenance_replay);
    let again = state
        .durable_persistent_gc(
            &mut objects,
            vec![],
            config,
            &crate::runtime::transaction::TransactionConfig::default(),
        )
        .unwrap();
    assert!(!again.complete && again.epoch == first.epoch);
    assert_eq!(snapshot_metadata(), before);
    assert!(runtime.begin_user_transaction_region().is_err());
    drop(lease);
    let completed = state
        .durable_persistent_gc(
            &mut objects,
            vec![],
            config,
            &crate::runtime::transaction::TransactionConfig::default(),
        )
        .unwrap();
    assert!(completed.complete);
    assert_eq!(completed.epoch, first.epoch);
    assert!(completed.reclaimed_chunks.contains(&key.chunk));
    assert!(runtime.begin_user_transaction_region().is_ok());
}

#[cfg(target_os = "linux")]
#[test]
fn whole_dead_two_files_same_local_extent_other_region_pin_does_not_block() {
    let directory = tempfile::tempdir().unwrap();
    let a = directory.path().join("a");
    let b = directory.path().join("b");
    let (log, key_a) = whole_dead_file(&a);
    drop(log);
    // Equal incarnation as well as local coordinates: region identity matters.
    std::fs::copy(&a, &b).unwrap();
    let key_b = SourceKey { region: 1, ..key_a };
    let opened = vec![
        FileBackedMemoryBlockRegion::open_for_test(&a).unwrap(),
        FileBackedMemoryBlockRegion::open_for_test(&b).unwrap(),
    ];
    let backend = crate::runtime::transaction::persist_region_set::MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(opened).unwrap();
    let mut log = TxDurableLog::with_backend(backend);
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let user = runtime.begin_user_transaction_region().unwrap();
    let lease = runtime.acquire_source_lease(key_b, &user).unwrap();
    drop(user);
    runtime.set_durable_gc_pending(true).unwrap();
    let admission = runtime.begin_durable_gc_with_policy().unwrap();
    let authority = runtime
        .source_retirement_authority(admission.permit())
        .unwrap();
    let before_b = chunk_metadata(&b, key_b);
    let mut cursor = GcObjectRetirementCursor::default();
    let mut retired_a = false;
    loop {
        let region = cursor.region;
        let progress = log
            .retire_dead_object_chunks_step(&mut cursor, 1, &mut |_| Ok(false), &authority)
            .unwrap();
        assert!(progress.work <= 1 && !progress.done);
        if region == 0 && progress.retired_data_chunks.contains(&key_a.chunk) {
            retired_a = true;
        }
        if progress.blocked {
            assert_eq!(cursor.region, 1);
            break;
        }
    }
    assert!(retired_a);
    assert_eq!(chunk_metadata(&b, key_b), before_b);
    assert!(
        !FileBackedMemoryBlockRegion::open_for_test(&a)
            .unwrap()
            .view()
            .block_meta(key_a.chunk)
            .unwrap()
            .is_active_or_sealed()
            .unwrap()
    );
    drop(lease);
    let progress = log
        .retire_dead_object_chunks_step(&mut cursor, 1, &mut |_| Ok(false), &authority)
        .unwrap();
    assert_eq!(progress.retired_data_chunks, vec![key_b.chunk]);
    assert!(!progress.blocked);
}

struct FaultRegion<'a> {
    inner: &'a mut FileBackedMemoryBlockRegion,
    runtime: &'a TransactionRegionRuntime,
    writes: usize,
    fail_write: Option<usize>,
    fail_flush: bool,
    fail_fence: bool,
}

impl PersistentGcRegion for FaultRegion<'_> {
    fn gc_view(&self) -> BlockRegionBackendView<'_> {
        self.inner.gc_view()
    }
    fn gc_num_blocks(&self) -> usize {
        self.inner.gc_num_blocks()
    }
    fn gc_block_meta(&self, block: u32) -> Result<crate::runtime::vm::block_region::GcBlockMeta> {
        self.inner.gc_block_meta(block)
    }
    fn gc_mark_block_large_free(&mut self, block: usize) -> Result<()> {
        self.inner.gc_mark_block_large_free(block)
    }
    fn gc_mutation_guard(
        &self,
    ) -> Result<Option<crate::runtime::vm::block_region::NativeMutationGuard>> {
        self.inner.gc_mutation_guard()
    }
    fn gc_write_block_meta(
        &mut self,
        block: usize,
        meta: crate::runtime::vm::block_region::GcBlockMeta,
    ) -> Result<()> {
        assert_eq!(self.runtime.source_lease_usage()?.unwrap().live_intents, 1);
        ensure!(
            self.fail_write != Some(self.writes),
            "injected whole-dead metadata write failure"
        );
        self.writes += 1;
        self.inner.gc_write_block_meta(block, meta)
    }
    fn gc_flush_block_meta_range(&self, start: usize, count: usize) -> Result<()> {
        assert_eq!(self.runtime.source_lease_usage()?.unwrap().live_intents, 1);
        ensure!(
            !self.fail_flush,
            "injected whole-dead metadata flush failure"
        );
        self.inner.gc_flush_block_meta_range(start, count)
    }
    fn gc_fence(&self) -> Result<()> {
        assert_eq!(self.runtime.source_lease_usage()?.unwrap().live_intents, 1);
        ensure!(
            !self.fail_fence,
            "injected whole-dead metadata fence failure"
        );
        self.inner.gc_fence()
    }
    fn gc_current_log_block(&self, stream: u32) -> Option<u32> {
        self.inner.gc_current_log_block(stream)
    }
    fn gc_current_data_chunk(&self, stream: u32) -> Option<u32> {
        self.inner.gc_current_data_chunk(stream)
    }
}

#[test]
fn whole_dead_backend_failure_quarantines_exclusion_through_refresh_and_reuse() {
    for fault in 0..5 {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fault");
        let (log, key) = whole_dead_file(&path);
        drop(log);
        let runtime = TransactionRegionRuntime::default();
        let _store = runtime.attach_store();
        runtime.set_durable_gc_pending(true).unwrap();
        let admission = runtime.begin_durable_gc_with_policy().unwrap();
        let authority = runtime
            .source_retirement_authority(admission.permit())
            .unwrap();
        let mut region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        let mut injected = FaultRegion {
            inner: &mut region,
            runtime: &runtime,
            writes: 0,
            fail_write: match fault {
                0 => Some(0),
                1 => Some(1),
                2 => Some(16),
                _ => None,
            },
            fail_flush: fault == 3,
            fail_fence: fault == 4,
        };
        assert!(
            retire_candidate(&authority, key, || {
                assert!(
                    runtime
                        .begin_source_retirement(key, admission.permit())
                        .is_err()
                );
                injected.gc_retire_generation(key.chunk, key.generation, false)
            })
            .is_err()
        );
        drop(injected);
        let usage = runtime.source_lease_usage().unwrap().unwrap();
        assert_eq!(
            (
                usage.live_leases,
                usage.live_intents,
                usage.quarantined_intents
            ),
            (0, 1, 1)
        );
        assert!(authority.try_begin(key).unwrap().is_none());
        let (id, quarantined) = runtime
            .quarantined_source_retirement_at(0, admission.permit())
            .unwrap()
            .unwrap();
        assert_eq!(quarantined, key);
        drop(region);
        let mut region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        region.refresh_from_image().unwrap();
        let reclaimed = !region
            .view()
            .block_meta(key.chunk)
            .unwrap()
            .is_active_or_sealed()
            .unwrap();
        if reclaimed {
            let reused = region.alloc_chunk(17).unwrap();
            assert_eq!(reused.start_block(), key.chunk as usize);
            assert_eq!(
                region.view().block_meta(key.chunk).unwrap().generation,
                key.generation + 1
            );
        }
        // A repair/reopen does not clear the registry's uncertain intent.
        drop(authority);
        drop(admission);
        runtime.set_durable_gc_pending(false).unwrap();
        let user = runtime.begin_user_transaction_region().unwrap();
        for generation in [key.generation, key.generation + 1] {
            assert!(
                runtime
                    .acquire_source_lease(SourceKey { generation, ..key }, &user)
                    .is_err()
            );
        }
        drop(user);
        runtime.set_durable_gc_pending(true).unwrap();
        let admission = runtime.begin_durable_gc_with_policy().unwrap();
        // Fixture outcome is now known from every span after successful repair.
        runtime
            .resolve_source_retirement(
                id,
                if reclaimed {
                    SourceRetirementOutcome::Committed
                } else {
                    SourceRetirementOutcome::Rejected
                },
                admission.permit(),
            )
            .unwrap();
        assert_eq!(
            runtime.source_lease_usage().unwrap().unwrap().live_intents,
            0
        );
    }
}

#[test]
fn whole_dead_refused_writable_tail_releases_intent_and_authority_rejects_wrong_permit() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("tail");
    let (log, _) = whole_dead_file(&path);
    drop(log);
    let mut region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let tail = region.gc_current_data_chunk(0x4000_0007).unwrap();
    let meta = region.view().block_meta(tail).unwrap();
    let incarnation = region.view().storage_incarnation().unwrap();
    let key = SourceKey {
        incarnation_high: incarnation.high,
        incarnation_low: incarnation.low,
        region: 0,
        chunk: tail,
        span_blocks: meta.chunk_blocks,
        generation: meta.generation,
    };
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    runtime.set_durable_gc_pending(true).unwrap();
    let admission = runtime.begin_durable_gc_with_policy().unwrap();
    let other = TransactionRegionRuntime::default();
    assert!(
        other
            .source_retirement_authority(admission.permit())
            .is_err()
    );
    assert!(other.source_lease_usage().unwrap().is_none());
    let authority = runtime
        .source_retirement_authority(admission.permit())
        .unwrap();
    assert!(
        authority
            .try_begin(SourceKey {
                span_blocks: 0,
                ..key
            })
            .is_err()
    );
    assert_eq!(
        retire_candidate(&authority, key, || {
            assert_eq!(runtime.source_lease_usage()?.unwrap().live_intents, 1);
            PersistentGcRegion::gc_retire_generation(&mut region, tail, meta.generation, false)
        })
        .unwrap(),
        Some(false)
    );
    assert_eq!(region.view().block_meta(tail).unwrap(), meta);
    let usage = runtime.source_lease_usage().unwrap().unwrap();
    assert_eq!((usage.live_intents, usage.quarantined_intents), (0, 0));
}
