use super::*;
use crate::runtime::transaction::persist::{GcObjectChunkRef, GcObjectRecordRef};
use crate::runtime::vm::PackedGranuleDomain;
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};

fn source_in_file(
    path: &Path,
    blocks: u32,
) -> (
    FileBackedMemoryBlockRegion,
    PersistentObjectRecordSource,
    GcObjectChunkRef,
) {
    let mut region = FileBackedMemoryBlockRegion::create_for_test(path, 64).unwrap();
    let bytes = if blocks == 1 {
        64
    } else {
        (blocks as usize - 1) * BLOCK_SIZE + 1
    };
    let chunk = region.alloc_data_chunk(0x4000_0007, 0, bytes).unwrap();
    region.flush_data_chunk(chunk).unwrap();
    region.fence().unwrap();
    drop(region);
    let mut region = FileBackedMemoryBlockRegion::open_for_test(path).unwrap();
    let payload = super::super::object_heap::encode_object_record_for_test(
        1,
        1,
        TypeLayoutId::DEFAULT_STRUCT.get(),
        &ObjectPayload::Struct(vec![ObjectValue::I32(7)]),
    )
    .unwrap();
    let record_len = payload.len() as u64;
    let publication = persist::PendingPublication::persistent_object(
        PackedGranuleDomain::TStruct,
        1,
        1,
        TypeLayoutId::DEFAULT_STRUCT.get(),
        payload,
    )
    .unwrap();
    let raw = persist::encode_data_record(&publication).unwrap();
    let stream = region.stream_cursor(0x4000_0007);
    let location = region.append_data_record(stream, &raw).unwrap();
    assert_eq!(location.chunk_start_block, chunk);
    region.flush_data_chunk(chunk).unwrap();
    region.fence().unwrap();
    let view = region.view();
    let incarnation = view.storage_incarnation().unwrap();
    let meta = view.block_meta(chunk).unwrap();
    assert_eq!(meta.chunk_blocks, blocks);
    let reference = GcObjectChunkRef {
        incarnation_high: incarnation.high,
        incarnation_low: incarnation.low,
        region: 0,
        chunk,
        generation: meta.generation,
        blocks,
    };
    let source = PersistentObjectRecordSource {
        mapped_source: view.mapped_region_source().unwrap(),
        location: PersistentObjectRecordLocation {
            data_block: location.data_block,
            data_offset: location.data_offset,
            data_record_offset: u64::from(location.data_block) * BLOCK_SIZE as u64
                + u64::from(location.data_offset),
            record_len,
        },
    };
    (region, source, reference)
}

fn install_obsolete(
    table: &mut ObjectTable,
    source: &PersistentObjectRecordSource,
) -> super::super::object_heap::TxRecordHandle {
    table
        .heap
        .install_mapped_persistent_record_from_source(
            ObjectId { object_index: 1 },
            ObjectKind::Struct,
            1,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            &source.mapped_source,
            &source.location,
        )
        .unwrap()
}

#[test]
fn chunk_cleanup_two_files_equal_addresses_and_cloned_incarnation_never_cross_discard() {
    for cloned in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let a_path = directory.path().join("a");
        let b_path = directory.path().join("b");
        let (a, source_a, chunk_a) = source_in_file(&a_path, 17);
        let (b, source_b, mut chunk_b) = if cloned {
            std::fs::copy(&a_path, &b_path).unwrap();
            let b = FileBackedMemoryBlockRegion::open_for_test(&b_path).unwrap();
            let source = PersistentObjectRecordSource {
                mapped_source: b.view().mapped_region_source().unwrap(),
                location: source_a.location.clone(),
            };
            (b, source, chunk_a)
        } else {
            source_in_file(&b_path, 17)
        };
        chunk_b.region = 1;
        assert_eq!(source_a.location, source_b.location);
        let scope_a = MappedChunkScope::new(&a.view(), chunk_a).unwrap();
        let scope_b = MappedChunkScope::new(&b.view(), chunk_b).unwrap();
        // A fresh wrapper over the same live mapping has different Arc identity.
        let fresh = PersistentObjectRecordSource {
            mapped_source: a.view().mapped_region_source().unwrap(),
            location: source_a.location.clone(),
        };
        assert!(!Arc::ptr_eq(&source_a.mapped_source, &fresh.mapped_source));
        assert!(scope_a.contains_source(&fresh).unwrap());
        assert!(!scope_a.contains_source(&source_b).unwrap());
        assert!(!scope_b.contains_source(&source_a).unwrap());
        let physical_before = a.view().block_meta(chunk_a.chunk).unwrap();
        let reference_a = GcObjectRecordRef {
            incarnation_high: chunk_a.incarnation_high,
            incarnation_low: chunk_a.incarnation_low,
            region: chunk_a.region,
            chunk: chunk_a.chunk,
            generation: chunk_a.generation,
            block: source_a.location.data_block,
            offset: source_a.location.data_offset,
            len: (source_a.location.record_len + 24) as u32,
            object: 1,
            version: 1,
            layout: TypeLayoutId::DEFAULT_STRUCT.get(),
            checksum: 0,
        };
        // Equal local coordinates (even with a cloned durable incarnation)
        // are proven distinct by actual backing identity, not ambiguous.
        assert!(!scope_a.names_record(&source_b, reference_a).unwrap());
        assert_eq!(a.view().block_meta(chunk_a.chunk).unwrap(), physical_before);
        let runtime = TransactionRegionRuntime::default();
        let _store = runtime.attach_store();
        let mut table = ObjectTable::default();
        table.set_shared_region_runtime(Some(runtime.clone()));
        let obsolete_a = install_obsolete(&mut table, &source_a);
        let obsolete_b = install_obsolete(&mut table, &source_b);
        runtime.set_durable_gc_pending(true).unwrap();
        let _gc = runtime.begin_durable_gc_with_policy().unwrap();
        let mut cursor = 0;
        let mut discarded = 0;
        let mut work = 0;
        loop {
            let progress = table
                .discard_obsolete_chunk_records_step(&mut cursor, 1, &scope_a)
                .unwrap();
            assert!(progress.work <= 1);
            work += progress.work;
            discarded += progress.discarded;
            if progress.done {
                break;
            }
        }
        assert_eq!((work, discarded), (2, 1));
        assert!(table.heap.header(obsolete_a).is_err());
        assert!(table.heap.header(obsolete_b).is_ok());
        assert_eq!(
            table.heap.payload(obsolete_b).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(7)])
        );
        cursor = 0;
        assert_eq!(
            table
                .discard_obsolete_chunk_records_step(&mut cursor, 3, &scope_b)
                .unwrap()
                .discarded,
            1
        );
    }
}

#[test]
fn chunk_cleanup_stale_generation_and_invalid_extent_fail_before_cursor_or_record_changes() {
    let directory = tempfile::tempdir().unwrap();
    let (mut region, source, chunk) = source_in_file(&directory.path().join("generation"), 17);
    let scope = MappedChunkScope::new(&region.view(), chunk).unwrap();
    for bad in [
        GcObjectChunkRef {
            generation: chunk.generation + 1,
            ..chunk
        },
        GcObjectChunkRef { blocks: 0, ..chunk },
        GcObjectChunkRef {
            blocks: u32::MAX,
            ..chunk
        },
        GcObjectChunkRef {
            incarnation_low: chunk.incarnation_low ^ 1,
            ..chunk
        },
    ] {
        assert!(MappedChunkScope::new(&region.view(), bad).is_err());
    }
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let mut table = ObjectTable::default();
    table.set_shared_region_runtime(Some(runtime.clone()));
    let handle = install_obsolete(&mut table, &source);
    runtime.set_durable_gc_pending(true).unwrap();
    let _gc = runtime.begin_durable_gc_with_policy().unwrap();
    let mut meta = region.view().block_meta(chunk.chunk).unwrap();
    meta.generation += 1;
    PersistentGcRegion::gc_write_block_meta(&mut region, chunk.chunk as usize, meta).unwrap();
    let mut cursor = 0;
    assert!(
        table
            .discard_obsolete_chunk_records_step(&mut cursor, 1, &scope)
            .is_err()
    );
    assert_eq!(cursor, 0);
    assert!(table.heap.header(handle).is_ok());
}

#[test]
fn chunk_cleanup_pinned_obsolete_aliases_survive_until_final_lease_drop() {
    let directory = tempfile::tempdir().unwrap();
    let (a, source_a, chunk_a) = source_in_file(&directory.path().join("pin-a"), 17);
    let (b, source_b, mut chunk_b) = source_in_file(&directory.path().join("pin-b"), 17);
    chunk_b.region = 1;
    let scope_a = MappedChunkScope::new(&a.view(), chunk_a).unwrap();
    let scope_b = MappedChunkScope::new(&b.view(), chunk_b).unwrap();
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let mut table = ObjectTable::default();
    table.set_shared_region_runtime(Some(runtime.clone()));
    let obsolete_a = install_obsolete(&mut table, &source_a);
    let obsolete_b = install_obsolete(&mut table, &source_b);
    let user = runtime.begin_user_transaction_region().unwrap();
    // A different generation still pins overlapping physical bytes (ABA).
    let key = super::super::region_runtime::SourceKey {
        generation: chunk_a.generation + 1,
        ..scope_a.source_key()
    };
    let lease = runtime.acquire_source_lease(key, &user).unwrap();
    let alias = lease.try_clone().unwrap();
    drop(user);
    runtime.set_durable_gc_pending(true).unwrap();
    let _gc = runtime.begin_durable_gc_with_policy().unwrap();
    assert!(runtime.source_span_is_pinned(scope_a.source_key()).unwrap());
    assert!(
        !runtime
            .source_span_is_pinned(super::super::region_runtime::SourceKey {
                region: 1,
                ..scope_a.source_key()
            })
            .unwrap()
    );
    assert!(
        !runtime
            .source_span_is_pinned(super::super::region_runtime::SourceKey {
                incarnation_low: chunk_a.incarnation_low ^ 1,
                ..scope_a.source_key()
            })
            .unwrap()
    );
    assert!(
        !runtime
            .source_span_is_pinned(super::super::region_runtime::SourceKey {
                chunk: chunk_a.chunk + chunk_a.blocks,
                ..scope_a.source_key()
            })
            .unwrap()
    );
    let mut cursor = 0;
    let pinned = table
        .discard_obsolete_chunk_records_step(&mut cursor, 3, &scope_a)
        .unwrap();
    assert_eq!((pinned.discarded, pinned.referenced), (0, 1));
    cursor = 0;
    assert_eq!(
        table
            .discard_obsolete_chunk_records_step(&mut cursor, 3, &scope_b)
            .unwrap()
            .discarded,
        1
    );
    assert!(table.heap.header(obsolete_b).is_err());
    drop(lease);
    cursor = 0;
    assert_eq!(
        table
            .discard_obsolete_chunk_records_step(&mut cursor, 3, &scope_a)
            .unwrap()
            .referenced,
        1
    );
    assert!(table.heap.header(obsolete_a).is_ok());
    drop(alias);
    cursor = 0;
    assert_eq!(
        table
            .discard_obsolete_chunk_records_step(&mut cursor, 3, &scope_a)
            .unwrap()
            .discarded,
        1
    );
    assert!(table.heap.header(obsolete_a).is_err());
}

#[test]
fn chunk_cleanup_record_matching_binds_scope_and_actual_record_address() {
    let directory = tempfile::tempdir().unwrap();
    let (region, source, chunk) = source_in_file(&directory.path().join("matching"), 17);
    let scope = MappedChunkScope::new(&region.view(), chunk).unwrap();
    let reference = GcObjectRecordRef {
        incarnation_high: chunk.incarnation_high,
        incarnation_low: chunk.incarnation_low,
        region: chunk.region,
        chunk: chunk.chunk,
        generation: chunk.generation,
        block: source.location.data_block,
        offset: source.location.data_offset,
        len: (source.location.record_len + 24) as u32,
        object: 1,
        version: 1,
        layout: TypeLayoutId::DEFAULT_STRUCT.get(),
        checksum: 0,
    };
    assert!(scope.names_record(&source, reference).unwrap());
    for other in [
        GcObjectRecordRef {
            region: 1,
            ..reference
        },
        GcObjectRecordRef {
            generation: reference.generation + 1,
            ..reference
        },
        GcObjectRecordRef {
            offset: reference.offset + 1,
            ..reference
        },
        GcObjectRecordRef {
            len: reference.len + 1,
            ..reference
        },
    ] {
        assert!(!scope.names_record(&source, other).unwrap());
    }
}

#[test]
fn chunk_cleanup_same_file_alias_authenticates_identity_without_retiring_physical_storage() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("alias");
    let (region, source, chunk) = source_in_file(&path, 17);
    let alias_region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let alias = PersistentObjectRecordSource {
        mapped_source: alias_region.view().mapped_region_source().unwrap(),
        location: source.location.clone(),
    };
    let scope = MappedChunkScope::new(&region.view(), chunk).unwrap();
    assert!(scope.contains_source(&alias).unwrap());
    let physical_before = region.view().block_meta(chunk.chunk).unwrap();
    let reference = GcObjectRecordRef {
        incarnation_high: chunk.incarnation_high,
        incarnation_low: chunk.incarnation_low,
        region: 0,
        chunk: chunk.chunk,
        generation: chunk.generation,
        block: source.location.data_block,
        offset: source.location.data_offset,
        len: (source.location.record_len + 24) as u32,
        object: 1,
        version: 1,
        layout: TypeLayoutId::DEFAULT_STRUCT.get(),
        checksum: 0,
    };
    assert!(scope.names_record(&alias, reference).unwrap());
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let mut table = ObjectTable::default();
    table.set_shared_region_runtime(Some(runtime.clone()));
    let record = install_obsolete(&mut table, &alias);
    runtime.set_durable_gc_pending(true).unwrap();
    let _gc = runtime.begin_durable_gc_with_policy().unwrap();
    let mut cursor = 0;
    assert_eq!(
        table
            .discard_obsolete_chunk_records_step(&mut cursor, 2, &scope)
            .unwrap()
            .discarded,
        1
    );
    assert!(table.heap.header(record).is_err());
    assert_eq!(
        region.view().block_meta(chunk.chunk).unwrap(),
        physical_before
    );
    assert!(physical_before.is_active_or_sealed().unwrap());
}

#[test]
fn chunk_cleanup_physical_identity_lookup_error_never_becomes_absence() {
    #[derive(Debug)]
    struct FailedIdentity(Arc<dyn MappedRegionSource>);
    impl MappedRegionSource for FailedIdentity {
        fn storage_coordination_key_for_range(
            &self,
            _: usize,
            _: usize,
        ) -> Result<
            Option<(
                crate::runtime::vm::block_region::StorageCoordinationKey,
                usize,
            )>,
        > {
            bail!("injected physical identity lookup failure")
        }
        fn with_mapped_slice(
            &self,
            offset: usize,
            len: usize,
            f: &mut dyn FnMut(&[u8]) -> Result<()>,
        ) -> Result<()> {
            self.0.with_mapped_slice(offset, len, f)
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let (region, mut source, chunk) = source_in_file(&directory.path().join("identity-error"), 1);
    source.mapped_source = Arc::new(FailedIdentity(source.mapped_source));
    let scope = MappedChunkScope::new(&region.view(), chunk).unwrap();
    assert!(
        scope
            .contains_source(&source)
            .unwrap_err()
            .to_string()
            .contains("identity lookup failure")
    );
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let mut table = ObjectTable::default();
    table.set_shared_region_runtime(Some(runtime.clone()));
    let record = install_obsolete(&mut table, &source);
    runtime.set_durable_gc_pending(true).unwrap();
    let _gc = runtime.begin_durable_gc_with_policy().unwrap();
    assert!(
        table
            .discard_obsolete_chunk_records_step(&mut 0, 2, &scope)
            .is_err()
    );
    assert!(table.heap.header(record).is_ok());
    assert!(
        region
            .view()
            .block_meta(chunk.chunk)
            .unwrap()
            .is_active_or_sealed()
            .unwrap()
    );
}
