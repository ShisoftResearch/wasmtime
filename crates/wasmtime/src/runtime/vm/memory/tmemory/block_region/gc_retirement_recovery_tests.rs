//! Explicit persisted-image cuts, not syscall/byte-tear fault injection.
//! Exercise production retirement repair before allocator rebuild and admission.
use super::retirement_repair::plan as repair_plan;
use super::*;
use crate::runtime::transaction::encode_object_record_for_test;
#[cfg(not(feature = "transaction-address-offset"))]
use crate::runtime::transaction::persist::GcCopyCertificate;
use crate::runtime::transaction::persist::{
    GcObjectRecordRef, GcObjectValidation, PendingPublication, TxDurableLog,
};
use crate::runtime::transaction::type_layout::{PersistentTypeLayout, TraceSlotKind, TypeLayoutId};
use crate::runtime::transaction::{
    ObjectId, ObjectPayload, ObjectValue, PersistentRecoveredRecordLocation,
};
use crate::runtime::vm::PackedGranuleDomain;
use std::path::{Path, PathBuf};

struct Seed {
    _directory: tempfile::TempDir,
    path: PathBuf,
    source: GcObjectRecordRef,
    replacement: GcObjectRecordRef,
}

fn seed() -> Seed {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("seed");
    let mut log = TxDurableLog::create_file_backed(&path, 96).unwrap();
    log.ensure_type_layout(&PersistentTypeLayout::Array {
        id: TypeLayoutId::new(101).unwrap(),
        fingerprint: 101,
        element_size: 20,
        element_kind: TraceSlotKind::Scalar,
    })
    .unwrap();
    let publication = retirement_array_publication(1);
    let record_len = publication.payload.len() as u64;
    // This seed is a parser/retirement source image, not an application
    // publisher admission or production GC producer test.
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
            record_len,
        })
        .unwrap();
    drop(log);
    // Reopening after rotation makes the large source a non-tail chunk.
    let mut image = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let sequence = image
        .data_chunk_header(source.chunk)
        .unwrap()
        .chunk_seq
        .checked_add(1)
        .unwrap();
    let tail = image
        .alloc_data_chunk(0x4000_0007, sequence, 65536)
        .unwrap();
    image.flush_data_chunk(tail).unwrap();
    image.fence().unwrap();
    drop(image);
    let mut log = TxDurableLog::open_file_backed(&path).unwrap();
    let mut validation = GcObjectValidation::from_reference(source, false).unwrap();
    while !log
        .validate_gc_object_step(&mut validation, 4096, 1)
        .unwrap()
        .done
    {}
    let proof = validation.finish().unwrap();
    #[cfg(not(feature = "transaction-address-offset"))]
    let replacement = {
        let mut context = log
            .gc_page_reader()
            .unwrap()
            .capture_copy_context()
            .unwrap();
        let provenance = context.prepare_source(source, 7).unwrap();
        let mut copy = log.begin_gc_object_copy(proof).unwrap();
        while !log.gc_copy_object_step(&mut copy, 4096).unwrap() {}
        while !log.verify_gc_copy_step(&mut copy, 4096, 1).unwrap().done {}
        let (replacement_proof, _) = log.finish_gc_object_copy(&mut copy).unwrap();
        let replacement = replacement_proof.reference();
        log.publish_gc_copy_certificate(
            GcCopyCertificate {
                serial: 1,
                epoch: 1,
                predecessor_serial: 0,
                kind: 7,
                origin: provenance.origin,
                expected: source,
                replacement,
            },
            copy.source_proof(),
            &replacement_proof,
        )
        .unwrap();
        drop(copy);
        drop(context);
        replacement
    };
    #[cfg(feature = "transaction-address-offset")]
    let replacement = {
        // Standalone copying has no Store root authority. Establish its actual
        // refusal, then use supported ordinary supersession for the SAME
        // 17-block dead/live geometry. No durable roots exist in this fixture;
        // assert_selected_copy requests object 1 explicitly on every reopen.
        let before = std::fs::read(&path).unwrap();
        let frontier = log
            .recover_region_snapshot()
            .unwrap()
            .unwrap()
            .application_frontier;
        {
            let _run = io_measurement::begin();
            let error = log.begin_gc_object_copy(proof).err().unwrap();
            assert!(format!("{error:#}").contains("without Store root authority"));
            let measured = io_measurement::snapshot();
            assert_eq!(measured.write_attempted_calls, 0);
            assert_eq!(measured.flush_attempted_calls, 0);
            assert_eq!(measured.fence_data_attempted_calls, 0);
            assert_eq!(measured.fence_all_attempted_calls, 0);
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(
            log.recover_region_snapshot()
                .unwrap()
                .unwrap()
                .application_frontier,
            frontier
        );
        let publication = retirement_array_publication(2);
        let record_len = publication.payload.len() as u64;
        let marker =
            crate::runtime::transaction::persist::test_support::publish_raw_publications_for_test(
                &mut log,
                31,
                2,
                &[publication],
            )
            .unwrap()[0];
        log.describe_gc_object_source(PersistentRecoveredRecordLocation {
            object_id: ObjectId { object_index: 1 },
            version: 2,
            data_block: marker.data_block,
            data_offset: marker.data_offset,
            record_len,
        })
        .unwrap()
    };
    drop(log);
    let seed = Seed {
        _directory: directory,
        path,
        source,
        replacement,
    };
    let image = raw_open(&seed.path);
    assert_selected_copy(&image, &seed);
    assert_eq!(
        image.block_metas[seed.source.chunk as usize].chunk_blocks,
        17
    );
    assert_ne!(seed.source.chunk, seed.replacement.chunk);
    seed
}

fn retirement_array_publication(version: u32) -> PendingPublication {
    let payload = encode_object_record_for_test(
        1,
        version,
        101,
        &ObjectPayload::Array(vec![ObjectValue::I32(7); 16 * BLOCK_SIZE / 20 + 1]),
    )
    .unwrap();
    PendingPublication::persistent_object(PackedGranuleDomain::TArray, 1, version, 101, payload)
        .unwrap()
}

// Open metadata without running the production orphan cleanup. This is also
// the ordering required to assess a repair BEFORE cleanup destroys identities.
fn raw_open(path: &Path) -> FileBackedMemoryBlockRegion {
    let mapping = FileBackedMapping::open_existing_path(path.to_path_buf()).unwrap();
    let blocks = mapping.len() / BLOCK_SIZE;
    let mut image = FileBackedMemoryBlockRegion::with_mapping(mapping, blocks).unwrap();
    let header = image.region_header().unwrap();
    image.validate_region_header(header).unwrap();
    image.load_block_meta_table(header).unwrap();
    image
}

fn persist_retired_subset(
    image: &mut FileBackedMemoryBlockRegion,
    head: BlockMeta,
    spans: &[usize],
) {
    let retired = BlockMeta {
        state: BlockState::Retired as u8,
        ..head
    };
    for &span in spans {
        assert!(span < head.chunk_blocks as usize);
        image
            .write_block_meta(head.chunk_start as usize + span, retired)
            .unwrap();
    }
    image
        .flush_block_meta_range(head.chunk_start as usize, head.chunk_blocks as usize)
        .unwrap();
    image.fence().unwrap();
}

fn assert_selected_copy(image: &FileBackedMemoryBlockRegion, seed: &Seed) {
    let recovered = recover_file_backed_region_snapshot(image).unwrap();
    let selected = recovered
        .materialize_reachable_objects_with_roots(&[1])
        .unwrap();
    assert_eq!(selected.len(), 1);
    assert_eq!(
        (
            selected[0].object_id,
            selected[0].version,
            selected[0].type_layout_id
        ),
        (
            seed.replacement.object,
            seed.replacement.version,
            seed.replacement.layout
        )
    );
    let expected =
        crate::runtime::transaction::persist::test_support::encode_persisted_publications_for_test(
            &[retirement_array_publication(seed.replacement.version)],
            &[
                crate::runtime::transaction::persist::DurableDataRecordPointer {
                    chunk_start_block: seed.replacement.chunk,
                    data_block: seed.replacement.block,
                    data_offset: seed.replacement.offset,
                    data_block_generation: seed.replacement.generation,
                    durable_region_index: seed.replacement.region,
                },
            ],
            |_| bail!("scalar repair fixture has no outside edges"),
        )
        .unwrap()
        .remove(0)
        .payload;
    selected[0]
        .with_view_record_bytes(&image.view(), &mut |bytes| {
            assert_eq!(bytes, expected.as_slice());
            Ok(())
        })
        .unwrap();
    assert_eq!(
        (selected[0].data_block, selected[0].data_offset),
        (seed.replacement.block, seed.replacement.offset)
    );
}

#[test]
fn retirement_reopen_17_block_persisted_write_and_flush_cuts() {
    let seed = seed();
    let image = raw_open(&seed.path);
    let head = image.block_metas[seed.source.chunk as usize];
    assert_eq!(head.chunk_blocks, 17);
    drop(image);
    // Cuts before writes 0..17, before the aggregate flush, and after flush.
    // Pre-flush persistence is allowed to contain any of these prefixes;
    // non-prefix span persistence is exercised separately below.
    for (stage, persisted) in (0..=17).chain(std::iter::once(17)).enumerate() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cut");
        std::fs::copy(&seed.path, &path).unwrap();
        let mut image = raw_open(&path);
        persist_retired_subset(&mut image, head, &(0..persisted).collect::<Vec<_>>());
        drop(image);
        let mut image = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        assert_selected_copy(&image, &seed);
        for span in 0..17 {
            let meta = image.block_metas[head.chunk_start as usize + span];
            let expected = if persisted > 0 {
                BlockState::Retired
            } else {
                head.state().unwrap()
            };
            assert_eq!(
                meta.state().unwrap(),
                expected,
                "stage {stage}, span {span}"
            );
            assert_eq!(meta.generation, head.generation);
        }
        let reusable =
            reusable_chunk_generation(&image.block_metas, head.chunk_start as usize, 17).unwrap();
        assert_eq!(
            reusable,
            if persisted > 0 {
                Some(head.generation + 1)
            } else {
                None
            }
        );
        if persisted > 0 {
            assert!(
                !PersistentGcRegion::gc_retire_generation(
                    &mut image,
                    head.chunk_start,
                    head.generation,
                    false
                )
                .unwrap()
            );
        }
        let allocated = image
            .alloc_data_chunk(0x4000_0008, 0, 16 * BLOCK_SIZE + 1)
            .unwrap();
        assert_eq!(
            allocated == head.chunk_start,
            persisted > 0,
            "stage {stage}"
        );
        if persisted > 0 {
            assert_eq!(
                image.block_metas[allocated as usize].generation,
                head.generation + 1
            );
        }
    }
}

#[test]
fn retirement_reopen_suffix_only_marker_repairs_before_rebuild() {
    let seed = seed();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("suffix-cut");
    std::fs::copy(&seed.path, &path).unwrap();
    let mut image = raw_open(&path);
    let head = image.block_metas[seed.source.chunk as usize];
    persist_retired_subset(&mut image, head, &[16]);
    drop(image);
    let mut image = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    assert_selected_copy(&image, &seed);
    assert_eq!(
        image.block_metas[head.chunk_start as usize]
            .state()
            .unwrap(),
        BlockState::Retired
    );
    assert_eq!(
        image.block_metas[head.chunk_start as usize + 16]
            .state()
            .unwrap(),
        BlockState::Retired
    );
    let before = image.block_metas.clone();
    assert!(
        !PersistentGcRegion::gc_retire_generation(
            &mut image,
            head.chunk_start,
            head.generation,
            false
        )
        .unwrap()
    );
    assert_eq!(image.block_metas, before);
    assert_eq!(
        reusable_chunk_generation(&image.block_metas, head.chunk_start as usize, 17).unwrap(),
        Some(head.generation + 1)
    );
}

#[test]
fn retirement_repair_survives_second_crash_and_suffix_anchor() {
    let seed = seed();
    let original = raw_open(&seed.path);
    let head = original.block_metas[seed.source.chunk as usize];
    drop(original);
    for second_cut in 0..=16 {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repair-cut");
        std::fs::copy(&seed.path, &path).unwrap();
        let mut image = raw_open(&path);
        // A suffix-only persisted marker must also anchor the whole extent.
        persist_retired_subset(&mut image, head, &[16]);
        let plan = repair_plan(
            &image.block_metas,
            reserved_metadata_blocks(image.block_metas.len()).unwrap(),
        )
        .unwrap();
        assert_eq!(plan.len(), 1);
        let interrupted = retirement_repair::apply_with(&mut image, &plan, |image, block| {
            if block == head.chunk_start as usize + second_cut {
                image.flush_block_meta_range(head.chunk_start as usize, 17)?;
                image.fence()?;
                bail!("injected crash before repair write {second_cut}");
            }
            Ok(())
        });
        assert_eq!(interrupted.is_err(), second_cut < 16);
        drop(image);
        let mut image = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        assert_selected_copy(&image, &seed);
        let allocated = image
            .alloc_data_chunk(0x4000_0008, 0, 16 * BLOCK_SIZE + 1)
            .unwrap();
        assert_eq!(allocated, head.chunk_start);
        assert_eq!(
            image.block_metas[allocated as usize].generation,
            head.generation + 1
        );
        let tail = image.alloc_data_chunk(0x4000_0008, 1, 64).unwrap();
        image.flush_data_chunk(allocated).unwrap();
        image.flush_data_chunk(tail).unwrap();
        image.fence().unwrap();
        drop(image);
        let mut image = raw_open(&path);
        let second_head = image.block_metas[allocated as usize];
        persist_retired_subset(&mut image, second_head, &[8]);
        drop(image);
        let mut image = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        assert_selected_copy(&image, &seed);
        let reused = image
            .alloc_data_chunk(0x4000_0009, 0, 16 * BLOCK_SIZE + 1)
            .unwrap();
        assert_eq!(reused, head.chunk_start);
        assert_eq!(
            image.block_metas[reused as usize].generation,
            head.generation + 2
        );
    }
}

#[test]
fn retirement_global_preflight_rejects_conflicts_without_mutation() {
    let head = BlockMeta::active(BlockKind::ObjectData, 9, 7, 2, 17);
    let retired = BlockMeta {
        state: BlockState::Retired as u8,
        ..head
    };
    let mut clean = vec![BlockMeta::free(); 24];
    clean[2..19].fill(head);
    clean[2] = retired;
    assert_eq!(repair_plan(&clean, 2).unwrap(), vec![retired]);
    for change in 0..6 {
        let mut metas = clean.clone();
        match change {
            0 => metas[18] = BlockMeta::free(),
            1 => metas[18].generation += 1,
            2 => metas[18].owner_thread += 1,
            3 => metas[18].kind = BlockKind::Log as u8,
            4 => metas[18].chunk_blocks -= 1,
            5 => {
                metas[18] = BlockMeta {
                    state: BlockState::Retired as u8,
                    chunk_start: 18,
                    chunk_blocks: 3,
                    ..head
                }
            }
            _ => unreachable!(),
        }
        let before = metas.clone();
        assert!(repair_plan(&metas, 2).is_err(), "conflict {change}");
        assert_eq!(metas, before);
    }
    // Two individually coherent retired extents that overlap cannot both pass.
    let mut overlapping = clean.clone();
    overlapping[19] = BlockMeta {
        state: BlockState::Retired as u8,
        chunk_start: 18,
        chunk_blocks: 3,
        ..head
    };
    assert!(repair_plan(&overlapping, 2).is_err());
}

#[test]
fn retirement_later_conflict_prevents_all_repair_writes_and_allocator_reset() {
    for conflict in 0..7 {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("later-conflict");
        let mut image = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
        let start = reserved_metadata_blocks(image.num_blocks()).unwrap();
        let first = BlockMeta::active(BlockKind::ObjectData, 0, 7, start as u32, 2);
        let later = BlockMeta::active(BlockKind::ObjectData, 9, 8, start as u32 + 2, 2);
        for (block, meta) in [
            (start, first),
            (start + 1, first),
            (start + 2, later),
            (start + 3, later),
        ] {
            image.write_block_meta(block, meta).unwrap();
        }
        persist_retired_subset(&mut image, first, &[0]);
        persist_retired_subset(&mut image, later, &[0]);
        let mut bad = later;
        match conflict {
            0 => bad.generation -= 1, // stale generation
            1 => bad.generation += 1, // partially persisted new allocation
            2 => bad = BlockMeta::free(),
            3 => bad.owner_thread += 1,
            4 => bad.kind = BlockKind::LinearUndo as u8,
            5 => bad.chunk_blocks += 1,
            6 => {
                bad = BlockMeta {
                    state: BlockState::Retired as u8,
                    chunk_start: start as u32 + 1,
                    chunk_blocks: 4,
                    ..later
                }
            }
            _ => unreachable!(),
        }
        // Deliberate corrupt image: the TRG5 writer now rejects live-body
        // mutation. Bypass it explicitly to retain this preflight-negative test.
        let offset = image.block_meta_offset(start + 3).unwrap();
        image.write(offset, &bad.as_bytes()).unwrap();
        image.block_metas[start + 3] = bad;
        image.flush_block_meta_range(start, 4).unwrap();
        image.fence().unwrap();
        let before = image.block_metas.clone();
        // Detect even an allocator reset on the failing path.
        image.block_entries[start].used = 1;
        assert!(
            image.rebuild_state_from_image().is_err(),
            "conflict {conflict}"
        );
        assert_eq!(image.block_entries[start].used, 1);
        assert_eq!(image.block_metas, before);
        drop(image);
        assert!(FileBackedMemoryBlockRegion::open_for_test(&path).is_err());
        assert_eq!(raw_open(&path).block_metas, before);
    }
}

#[test]
fn retirement_plan_accepts_zero_generation_and_log_singletons_rejects_bad_bounds() {
    let active = BlockMeta::active(BlockKind::Log, 0, 7, 2, 1);
    let retired = BlockMeta {
        state: BlockState::Retired as u8,
        ..active
    };
    let mut metas = vec![BlockMeta::free(); 8];
    metas[2] = retired;
    assert_eq!(repair_plan(&metas, 2).unwrap(), vec![retired]);
    for bad in [
        BlockMeta {
            chunk_blocks: 0,
            ..retired
        },
        BlockMeta {
            chunk_blocks: 2,
            ..retired
        },
        BlockMeta {
            chunk_start: 1,
            ..retired
        },
        BlockMeta {
            chunk_start: u32::MAX,
            ..retired
        },
        BlockMeta {
            kind: BlockKind::Metadata as u8,
            ..retired
        },
    ] {
        metas[2] = bad;
        assert!(repair_plan(&metas, 2).is_err());
    }
}

#[test]
fn retirement_orphan_cleanup_preserves_higher_generation_through_reopen_and_allocation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("orphan-generation");
    let mut image = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
    let start = reserved_metadata_blocks(image.num_blocks()).unwrap();
    let orphan = BlockMeta::active(BlockKind::ObjectData, 11, 7, start as u32, 2);
    image.write_block_meta(start, orphan).unwrap();
    image.write_block_meta(start + 1, orphan).unwrap();
    image.flush_block_meta_range(start, 2).unwrap();
    image.fence().unwrap();
    drop(image);
    let image = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let free = BlockMeta {
        generation: 11,
        ..BlockMeta::free()
    };
    assert_eq!(&image.block_metas[start..start + 2], &[free; 2]);
    drop(image);
    let mut image = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let allocated = image.alloc_chunk(2).unwrap();
    assert_eq!(allocated.start_block(), start);
    assert_eq!(image.block_metas[start].generation, 11);
}

#[cfg(unix)]
#[test]
fn retirement_dax_rebuild_uses_shared_preflight_and_preserves_orphan_generation() {
    let mut image = DaxPmemBlockRegion::new_for_test(32).unwrap();
    let start = reserved_metadata_blocks(image.num_blocks()).unwrap();
    let head = BlockMeta::active(BlockKind::ObjectData, 0, 7, start as u32, 17);
    for block in start..start + 17 {
        image.write_block_meta(block, head).unwrap();
    }
    image
        .write_block_meta(
            start + 16,
            BlockMeta {
                state: BlockState::Retired as u8,
                ..head
            },
        )
        .unwrap();
    image.rebuild_state_from_image().unwrap();
    assert!(
        image.block_metas[start..start + 17]
            .iter()
            .all(|meta| meta.state().unwrap() == BlockState::Retired)
    );
    assert_eq!(
        reusable_chunk_generation(&image.block_metas, start, 17).unwrap(),
        Some(1)
    );
    let orphan = BlockMeta::active(BlockKind::ObjectData, 12, 7, start as u32 + 17, 1);
    image.write_block_meta(start + 17, orphan).unwrap();
    image.rebuild_state_from_image().unwrap();
    assert_eq!(
        image.block_metas[start + 17],
        BlockMeta {
            generation: 12,
            ..BlockMeta::free()
        }
    );
}

struct RepairObserver<'a> {
    image: &'a mut FileBackedMemoryBlockRegion,
    writes: usize,
    fail_flush: bool,
    fail_fence: bool,
    flushes: core::cell::Cell<usize>,
    fences: core::cell::Cell<usize>,
}

impl PersistentGcRegion for RepairObserver<'_> {
    fn gc_view(&self) -> BlockRegionBackendView<'_> {
        self.image.gc_view()
    }
    fn gc_num_blocks(&self) -> usize {
        self.image.gc_num_blocks()
    }
    fn gc_block_meta(&self, block: u32) -> Result<BlockMeta> {
        self.image.gc_block_meta(block)
    }
    fn gc_mark_block_large_free(&mut self, block: usize) -> Result<()> {
        self.image.gc_mark_block_large_free(block)
    }
    fn gc_mutation_guard(
        &self,
    ) -> Result<Option<crate::runtime::vm::block_region::NativeMutationGuard>> {
        self.image.gc_mutation_guard()
    }
    fn gc_write_block_meta(&mut self, block: usize, meta: BlockMeta) -> Result<()> {
        self.writes += 1;
        self.image.gc_write_block_meta(block, meta)
    }
    fn gc_flush_block_meta_range(&self, start: usize, count: usize) -> Result<()> {
        self.flushes.set(self.flushes.get() + 1);
        ensure!(!self.fail_flush, "injected retirement flush failure");
        self.image.gc_flush_block_meta_range(start, count)
    }
    fn gc_fence(&self) -> Result<()> {
        self.fences.set(self.fences.get() + 1);
        ensure!(!self.fail_fence, "injected retirement fence failure");
        self.image.gc_fence()
    }
    fn gc_current_log_block(&self, stream: u32) -> Option<u32> {
        self.image.gc_current_log_block(stream)
    }
    fn gc_current_data_chunk(&self, stream: u32) -> Option<u32> {
        self.image.gc_current_data_chunk(stream)
    }
}

#[test]
fn retirement_idempotent_reopen_has_zero_repair_writes_but_stabilizes_metadata() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("idempotent");
    let mut image = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
    let start = reserved_metadata_blocks(image.num_blocks()).unwrap();
    let head = BlockMeta::active(BlockKind::ObjectData, 0, 7, start as u32, 17);
    for block in start..start + 17 {
        image.write_block_meta(block, head).unwrap();
    }
    persist_retired_subset(&mut image, head, &[16]);
    let plan = repair_plan(&image.block_metas, start).unwrap();
    let mut observer = RepairObserver {
        image: &mut image,
        writes: 0,
        fail_flush: false,
        fail_fence: false,
        flushes: core::cell::Cell::new(0),
        fences: core::cell::Cell::new(0),
    };
    let mut callbacks = 0;
    retirement_repair::apply_with(&mut observer, &plan, |_, _| {
        callbacks += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        (
            observer.writes,
            callbacks,
            observer.flushes.get(),
            observer.fences.get()
        ),
        (16, 16, 1, 1)
    );
    drop(observer);
    drop(image);
    // Read a fresh mapping, as actual reopen does, then observe the shared
    // production repair routine. Uniform observed retirement still needs a durability barrier.
    let mut image = raw_open(&path);
    let plan = repair_plan(&image.block_metas, start).unwrap();
    let mut observer = RepairObserver {
        image: &mut image,
        writes: 0,
        fail_flush: false,
        fail_fence: false,
        flushes: core::cell::Cell::new(0),
        fences: core::cell::Cell::new(0),
    };
    retirement_repair::apply_with(&mut observer, &plan, |_, _| {
        bail!("unchanged span reached write hook")
    })
    .unwrap();
    assert_eq!(
        (
            observer.writes,
            observer.flushes.get(),
            observer.fences.get()
        ),
        (0, 1, 1)
    );
    drop(observer);
    drop(image);
    let image = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    assert_eq!(
        reusable_chunk_generation(&image.block_metas, start, 17).unwrap(),
        Some(1)
    );
}

#[test]
fn retirement_failed_flush_or_fence_uniform_retry_stabilizes_before_allocator_reset() {
    for fail_flush in [true, false] {
        for fresh_mapping in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("failed-durability");
            let mut image = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
            let start = reserved_metadata_blocks(image.num_blocks()).unwrap();
            let head = BlockMeta::active(BlockKind::ObjectData, 0, 7, start as u32, 17);
            for block in start..start + 17 {
                image.write_block_meta(block, head).unwrap();
            }
            persist_retired_subset(&mut image, head, &[16]);
            let plan = repair_plan(&image.block_metas, start).unwrap();
            image.block_entries[start].used = 1;
            let mut observer = RepairObserver {
                image: &mut image,
                writes: 0,
                fail_flush,
                fail_fence: !fail_flush,
                flushes: core::cell::Cell::new(0),
                fences: core::cell::Cell::new(0),
            };
            assert!(retirement_repair::apply(&mut observer, &plan).is_err());
            assert_eq!(observer.writes, 16);
            assert_eq!(observer.image.block_entries[start].used, 1);
            drop(observer);
            if fresh_mapping {
                drop(image);
                // Reopen without a power crash: shared page cache may expose
                // all Retired writes even though the durability call failed.
                image = raw_open(&path);
                image.block_entries[start].used = 1;
            }
            let plan = repair_plan(&image.block_metas, start).unwrap();
            assert!(
                image.block_metas[start..start + 17]
                    .iter()
                    .all(|meta| meta.state().unwrap() == BlockState::Retired)
            );
            let mut observer = RepairObserver {
                image: &mut image,
                writes: 0,
                fail_flush,
                fail_fence: !fail_flush,
                flushes: core::cell::Cell::new(0),
                fences: core::cell::Cell::new(0),
            };
            assert!(retirement_repair::apply(&mut observer, &plan).is_err());
            assert_eq!(observer.writes, 0);
            assert_eq!(observer.flushes.get(), 1);
            assert_eq!(observer.fences.get(), usize::from(!fail_flush));
            assert_eq!(observer.image.block_entries[start].used, 1);
            drop(observer);
            // Exercise the actual refresh entry point after the failed
            // attempts. It must stabilize uniform metadata before resetting
            // allocator state, despite having no metadata bytes to rewrite.
            let _measurement = io_measurement::begin();
            image.refresh_from_image().unwrap();
            let measured = io_measurement::snapshot();
            assert_eq!(measured.write_attempted_calls, 0);
            // The retired extent and the remaining Free run are both stabilized.
            assert_eq!(measured.flush_successful_calls, 2);
            assert_eq!(measured.fence_data_successful_calls, 1);
            assert_eq!(image.block_entries[start].used, 0);
            assert_eq!(
                reusable_chunk_generation(&image.block_metas, start, 17).unwrap(),
                Some(1)
            );
        }
    }
}

#[test]
fn retirement_orphan_free_failed_durability_retry_stabilizes_without_rewriting() {
    for fail_flush in [true, false] {
        for fresh_mapping in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("dirty-free");
            let mut image = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
            let start = reserved_metadata_blocks(image.num_blocks()).unwrap();
            let orphan = BlockMeta::active(BlockKind::ObjectData, 11, 7, start as u32, 2);
            for block in start..start + 2 {
                image.write_block_meta(block, orphan).unwrap();
            }
            image.flush_block_meta_range(start, 2).unwrap();
            image.fence().unwrap();
            // The actual orphan-cleanup stores, followed by failed durability.
            for block in start..start + 2 {
                image
                    .write_block_meta(block, retirement_repair::orphan_free(orphan))
                    .unwrap();
            }
            image.block_entries[start].used = 1;
            let free = retirement_repair::free_runs(&image.block_metas, start).unwrap();
            let mut observer = RepairObserver {
                image: &mut image,
                writes: 0,
                fail_flush,
                fail_fence: !fail_flush,
                flushes: core::cell::Cell::new(0),
                fences: core::cell::Cell::new(0),
            };
            assert!(retirement_repair::apply_for_rebuild(&mut observer, &[], &free).is_err());
            assert_eq!(observer.writes, 0);
            assert_eq!(observer.image.block_entries[start].used, 1);
            drop(observer);
            if fresh_mapping {
                drop(image);
                image = raw_open(&path);
                image.block_entries[start].used = 1;
            }
            let _measurement = io_measurement::begin();
            image.refresh_from_image().unwrap();
            let measured = io_measurement::snapshot();
            assert_eq!(measured.write_attempted_calls, 0);
            assert_eq!(measured.flush_successful_calls, 1);
            assert_eq!(measured.fence_data_successful_calls, 1);
            assert_eq!(image.block_entries[start].used, 0);
            assert_eq!(
                image.block_metas[start],
                BlockMeta {
                    generation: 11,
                    ..BlockMeta::free()
                }
            );
            let allocated = image.alloc_chunk(2).unwrap();
            assert_eq!(allocated.start_block(), start);
            assert_eq!(image.block_metas[start].generation, 11);
        }
    }
}

#[test]
fn retirement_late_noncanonical_free_prevents_all_repair_writes() {
    for field in 0..6 {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("late-invalid-free");
        let mut image = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
        let start = reserved_metadata_blocks(image.num_blocks()).unwrap();
        let head = BlockMeta::active(BlockKind::ObjectData, 0, 7, start as u32, 2);
        image.write_block_meta(start, head).unwrap();
        image.write_block_meta(start + 1, head).unwrap();
        persist_retired_subset(&mut image, head, &[0]);
        let mut invalid = BlockMeta {
            generation: 11,
            ..BlockMeta::free()
        };
        match field {
            0 => invalid.kind = BlockKind::ObjectData as u8,
            1 => invalid.owner_thread = 7,
            2 => invalid.chunk_start = 31,
            3 => invalid.chunk_blocks = 1,
            4 => invalid.reserved0 = 1,
            5 => invalid.reserved1 = 1,
            _ => unreachable!(),
        }
        image.write_block_meta(31, invalid).unwrap();
        image.flush_block_meta_range(31, 1).unwrap();
        image.fence().unwrap();
        assert_eq!(repair_plan(&image.block_metas, start).unwrap().len(), 1);
        let before = image.block_metas.clone();
        let offset = image.block_meta_offset(0).unwrap();
        let bytes_before = image
            .read(offset, image.num_blocks() * BlockMeta::BYTE_LEN)
            .unwrap();
        image.block_entries[start].used = 1;
        assert!(
            image.rebuild_state_from_image().is_err(),
            "invalid Free field {field}"
        );
        assert_eq!(image.block_entries[start].used, 1);
        assert_eq!(image.block_metas, before);
        assert_eq!(
            image.read(offset, bytes_before.len()).unwrap(),
            bytes_before
        );
    }
}
