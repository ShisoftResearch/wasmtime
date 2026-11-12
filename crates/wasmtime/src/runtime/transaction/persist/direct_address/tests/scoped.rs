//! User-scoped threat tests. Mutations happen before authentication or after the
//! prior scope has ended: already-checked bytes are not required to detect an
//! illegal concurrent corruption while User admission and leases remain live.
use super::super::user_read::DirectUserAddressSpace;
use super::*;

fn expected_i32(value: i32) -> DirectObjectReadResult {
    DirectObjectReadResult::Value(DirectObjectValue::Value(ObjectValue::I32(value)))
}

fn assert_no_leases(runtime: &TransactionRegionRuntime) {
    assert_eq!(
        runtime
            .source_lease_usage()
            .unwrap()
            .map_or(0, |usage| usage.live_leases),
        0
    );
}

#[test]
fn scoped_projection_preserves_pointer_identity_kind_and_payload_bounds() -> Result<()> {
    let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(17)]));
    let reader = DirectUserAddressSpace::from_strict(fixture.space.clone());
    let user = fixture.runtime.begin_user_transaction_region()?;
    {
        let scope = reader.scope(&user)?;
        let record = scope.resolve(fixture.pointer)?;
        assert_eq!(record.reference(), fixture.pointer);
        assert_eq!(record.identity(), ObjectId { object_index: 7 });
        assert_eq!(record.kind(), ObjectKind::Struct);
        assert_eq!(record.read(ObjectRead::StructField(0))?, expected_i32(17));
        assert!(record.read(ObjectRead::StructField(1)).is_err());
        assert!(record.read(ObjectRead::ArrayElement(0)).is_err());
    }
    assert_no_leases(&fixture.runtime);
    Ok(())
}

#[test]
fn foreign_user_permit_cannot_create_a_scope_on_this_adapter() -> Result<()> {
    let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(17)]));
    let reader = DirectUserAddressSpace::from_strict(fixture.space.clone());
    let foreign = TransactionRegionRuntime::default();
    let wrong_user = foreign.begin_user_transaction_region()?;
    assert!(reader.scope(&wrong_user).is_err());
    assert_no_leases(&fixture.runtime);
    let user = fixture.runtime.begin_user_transaction_region()?;
    let scope = reader.scope(&user)?;
    assert_eq!(
        scope
            .resolve(fixture.pointer)?
            .read(ObjectRead::StructField(0))?,
        expected_i32(17)
    );
    Ok(())
}

#[test]
fn stale_generation_and_cached_identity_do_not_redirect_to_a_valid_object() -> Result<()> {
    let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(17)]));
    let reader = DirectUserAddressSpace::from_strict(fixture.space.clone());
    let user = fixture.runtime.begin_user_transaction_region()?;
    {
        let scope = reader.scope(&user)?;
        let stale = PersistentDirectRef::new(
            fixture.pointer.file_offset(),
            fixture.pointer.generation() + 1,
        )?;
        assert!(scope.resolve(stale).is_err());
        assert!(
            scope
                .resolve_with_cached_identity(fixture.pointer, ObjectId { object_index: 8 })
                .is_err()
        );
        let valid =
            scope.resolve_with_cached_identity(fixture.pointer, ObjectId { object_index: 7 })?;
        assert_eq!(valid.reference(), fixture.pointer);
        assert_eq!(valid.read(ObjectRead::StructField(0))?, expected_i32(17));
    }
    assert_no_leases(&fixture.runtime);
    Ok(())
}

#[test]
fn scoped_reference_at_offset_rejects_misaligned_and_outside_offsets() -> Result<()> {
    let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(17)]));
    let reader = DirectUserAddressSpace::from_strict(fixture.space.clone());
    let user = fixture.runtime.begin_user_transaction_region()?;
    let scope = reader.scope(&user)?;
    for offset in [
        fixture.pointer.file_offset() + 2,
        fixture.space.view().bytes_len() as u64,
        u64::MAX,
    ] {
        assert!(scope.reference_at_record_offset(offset).is_err());
    }
    let record = scope.reference_at_record_offset(fixture.pointer.file_offset())?;
    assert_eq!(record.reference(), fixture.pointer);
    assert_eq!(record.read(ObjectRead::StructField(0))?, expected_i32(17));
    Ok(())
}

#[test]
fn fresh_scope_rejects_malformed_headers_and_complete_declared_extents() -> Result<()> {
    for fault in 0..4 {
        let fixture = Fixture::new(ObjectPayload::Array(vec![ObjectValue::I32(17)]));
        match fault {
            0 => fixture.write(OUTER_BYTES + 8, &999u64.to_le_bytes()),
            1 => fixture.write(16, &u32::MAX.to_le_bytes()),
            2 => fixture.write(
                OUTER_BYTES + size_of::<TxObjectHeader>(),
                &2u32.to_le_bytes(),
            ),
            _ => fixture.write(OUTER_BYTES + 22, &0u16.to_le_bytes()),
        }
        let reader = DirectUserAddressSpace::from_strict(fixture.space.clone());
        let user = fixture.runtime.begin_user_transaction_region()?;
        {
            let scope = reader.scope(&user)?;
            assert!(
                scope.resolve(fixture.pointer).is_err(),
                "malformed scoped record case {fault}"
            );
        }
        assert_no_leases(&fixture.runtime);
    }
    Ok(())
}

#[test]
fn ending_scope_discards_record_authentication_even_when_adapter_is_cached() -> Result<()> {
    let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(17)]));
    let reader = DirectUserAddressSpace::from_strict(fixture.space.clone());
    {
        let user = fixture.runtime.begin_user_transaction_region()?;
        let scope = reader.scope(&user)?;
        assert_eq!(
            scope
                .resolve(fixture.pointer)?
                .read(ObjectRead::StructField(0))?,
            expected_i32(17)
        );
    }
    assert_no_leases(&fixture.runtime);
    // No record or read scope survives this test-only corruption.
    fixture.write(OUTER_BYTES + 8, &999u64.to_le_bytes());
    let user = fixture.runtime.begin_user_transaction_region()?;
    {
        let scope = reader.scope(&user)?;
        assert!(scope.resolve(fixture.pointer).is_err());
    }
    assert_no_leases(&fixture.runtime);
    Ok(())
}

#[test]
fn validated_neighbor_in_same_chunk_does_not_authenticate_a_different_record() -> Result<()> {
    use crate::runtime::transaction::direct_chain::DirectPublicationKey;
    use crate::runtime::transaction::persist::direct_chain_format::{self, VersionMetadata};
    let dir = tempfile::tempdir()?;
    let mut native =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("neighbors"), 32)?;
    let mut pointers = Vec::new();
    let mut chunks = Vec::new();
    // The production direct-publication allocator may reserve one chunk per
    // object. The native append API deliberately places these two valid frames
    // on one stream/chunk, so the cache-sharing threat is actually exercised.
    for (id, value) in [(7, 17), (8, 29)] {
        let body = encode_object_record_for_test(
            id,
            3,
            101,
            &ObjectPayload::Struct(vec![ObjectValue::I32(value)]),
        )?;
        let outer = TxDataRecordHeader {
            logical_id: crate::runtime::vm::pack_object_granule_id(
                PackedGranuleDomain::TStruct,
                id,
            )?,
            version: 3,
            kind: PackedGranuleDomain::TStruct as u16,
            role: 0,
            payload_len: u32::try_from(body.len())?,
            type_info: 101,
        };
        let allocation = direct_chain_format::encode_version_record(
            [outer.as_bytes().as_slice(), body.as_slice()].concat(),
            VersionMetadata {
                predecessor: 0,
                timestamp: 7,
                publication: DirectPublicationKey {
                    stream: 7,
                    transaction: 7,
                },
            },
        )?;
        let stream = native.stream_cursor(0x4000_0007);
        let at = native.append_data_record(stream, &allocation)?;
        chunks.push(at.chunk_start_block);
        pointers.push(PersistentDirectRef::new(
            u64::from(at.data_block) * BLOCK_SIZE as u64 + u64::from(at.data_offset),
            native.block_generation(at.data_block)?,
        )?);
    }
    assert_eq!(chunks[0], chunks[1]);
    native.write(
        pointers[1].file_offset() as usize + OUTER_BYTES + 8,
        &999u64.to_le_bytes(),
    )?;
    native.flush_data_chunk(chunks[0])?;
    native.fence()?;
    let runtime = TransactionRegionRuntime::default();
    let _attachment = runtime.attach_store_for_test();
    runtime.storage_execution_owner()?.claim(vec![
        native
            .view()
            .mapped_region_source()
            .unwrap()
            .backing_lifetime_pin()?,
    ])?;
    let strict = DirectAddressSpace::from_mapped_regions(
        vec![MappedGcReadBackend::from_view(&native.view())?],
        native.view().storage_incarnation()?,
        runtime.clone(),
    )?;
    let reader = DirectUserAddressSpace::from_strict(strict);
    let user = runtime.begin_user_transaction_region()?;
    {
        let scope = reader.scope(&user)?;
        let first = scope.resolve(pointers[0])?;
        assert_eq!(first.read(ObjectRead::StructField(0))?, expected_i32(17));
        assert!(
            scope.resolve(pointers[1]).is_err(),
            "a checked chunk must not stand in for new record validation"
        );
    }
    assert_no_leases(&runtime);
    Ok(())
}

#[test]
fn cached_log_adapter_still_rejects_a_foreign_runtime_request() -> Result<()> {
    let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(17)]));
    let cached = fixture
        .log
        .direct_user_address_space(fixture.runtime.clone())?;
    let foreign = TransactionRegionRuntime::default();
    assert!(fixture.log.direct_user_address_space(foreign).is_err());
    // Failure to build an unauthorized descriptor must not poison the valid one.
    let user = fixture.runtime.begin_user_transaction_region()?;
    let scope = cached.scope(&user)?;
    assert_eq!(
        scope
            .resolve(fixture.pointer)?
            .read(ObjectRead::StructField(0))?,
        expected_i32(17)
    );
    Ok(())
}

#[test]
fn reopening_log_has_a_fresh_descriptor_cache_and_old_adapter_remains_bound() -> Result<()> {
    let mut fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(17)]));
    let cached = fixture
        .log
        .direct_user_address_space(fixture.runtime.clone())?;
    {
        let user = fixture.runtime.begin_user_transaction_region()?;
        let scope = cached.scope(&user)?;
        assert_eq!(
            scope
                .resolve(fixture.pointer)?
                .read(ObjectRead::StructField(0))?,
            expected_i32(17)
        );
    }
    assert_no_leases(&fixture.runtime);
    let old_resolved = cached.counters().resolved;
    // Supported replacement is a new TxDurableLog, with its own empty cache.
    // Reopen the same storage cohort; do not invent private backend swapping or
    // try to publish a different file through this runtime's existing issuer.
    fixture.log = TxDurableLog::open_file_backed_for_execution(
        &fixture.path,
        fixture.runtime.storage_execution_owner()?,
    )?;
    assert!(fixture.log.direct_user_reader.lock().unwrap().is_none());
    let rebound = fixture
        .log
        .direct_user_address_space(fixture.runtime.clone())?;
    assert_eq!(rebound.counters().resolved, 0);
    {
        let user = fixture.runtime.begin_user_transaction_region()?;
        let scope = rebound.scope(&user)?;
        let record = scope.resolve(fixture.pointer)?;
        assert_eq!(record.identity(), ObjectId { object_index: 7 });
        assert_eq!(record.read(ObjectRead::StructField(0))?, expected_i32(17));
    }
    assert_eq!(rebound.counters().resolved, 1);
    assert_eq!(
        cached.counters().resolved,
        old_resolved,
        "the new log must not silently borrow the old descriptor's cache"
    );
    // An externally retained adapter remains valid for its original backing.
    let user = fixture.runtime.begin_user_transaction_region()?;
    let scope = cached.scope(&user)?;
    assert_eq!(
        scope
            .resolve(fixture.pointer)?
            .read(ObjectRead::StructField(0))?,
        expected_i32(17)
    );
    Ok(())
}

#[test]
fn fresh_scope_rejects_noncanonical_region_geometry_before_record_access() -> Result<()> {
    use crate::runtime::vm::block_region::DirectRegionHeader;
    for fault in 0..8 {
        let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(17)]));
        let reader = DirectUserAddressSpace::from_strict(fixture.space.clone());
        let mut native = fixture.native();
        let mut header = DirectRegionHeader::from_bytes(native.view().read(0, 48)?)?;
        // These are new-scope image faults, not mutation of checked facts in an
        // active scope. In particular the first four can remain numerically
        // within capacity yet describe an unsupported/overlapping table layout.
        match fault {
            0 => header.block_table_start_block += 1,
            1 => header.block_table_block_count += 1,
            2 => header.metadata_descs_start_block += 1,
            3 => header.metadata_descs_block_count += 1,
            4 => header.num_descs = u32::MAX,
            5 => header.num_blocks = u32::MAX,
            6 => header.storage_incarnation.low ^= 1,
            _ => header.block_size *= 2,
        }
        native.write(0, &header.as_bytes())?;
        let user = fixture.runtime.begin_user_transaction_region()?;
        assert!(
            reader.scope(&user).is_err(),
            "noncanonical scoped geometry case {fault}"
        );
        assert_eq!(reader.counters().resolved, 0);
        assert_no_leases(&fixture.runtime);
    }
    Ok(())
}

#[test]
fn durable_tail_must_cover_forward_cell_not_just_object_and_immutable_auxiliary() -> Result<()> {
    use crate::runtime::transaction::persist::direct_chain_format::AUX_IMMUTABLE_BYTES;
    let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(17)]));
    let reader = DirectUserAddressSpace::from_strict(fixture.space.clone());
    let mut native = fixture.native();
    let start = fixture.pointer.file_offset() as usize;
    let inner = TxObjectHeader::read_from_prefix(
        &native
            .view()
            .read(start + OUTER_BYTES, size_of::<TxObjectHeader>())?,
    )?;
    let base = fixture.marker.chunk_start_block as usize * BLOCK_SIZE;
    let mut chunk = native
        .view()
        .valid_data_chunk_header(fixture.marker.chunk_start_block)?
        .context("fixture lacks a valid data chunk")?;
    let cut = start - base + OUTER_BYTES + inner.record_len as usize + AUX_IMMUTABLE_BYTES;
    chunk.tail_block_delta = u32::try_from(cut / BLOCK_SIZE)?;
    chunk.tail_in_block = u32::try_from(cut % BLOCK_SIZE)?;
    // The eight-byte forward cell is still physically mapped and within chunk
    // capacity, but it is now outside the accepted durable allocation tail.
    native.write(base, &chunk.as_bytes())?;
    let user = fixture.runtime.begin_user_transaction_region()?;
    {
        let scope = reader.scope(&user)?;
        assert!(scope.resolve(fixture.pointer).is_err());
    }
    assert_eq!(reader.counters().resolved, 0);
    assert_no_leases(&fixture.runtime);
    Ok(())
}

#[test]
fn newly_touched_distant_block_requires_its_own_post_lease_generation_proof() -> Result<()> {
    let elements = (2 * BLOCK_SIZE / VALUE_BYTES) + 1;
    let last = elements - 1;
    let fixture = Fixture::new(ObjectPayload::Array(vec![ObjectValue::I32(17); elements]));
    let reader = DirectUserAddressSpace::from_strict(fixture.space.clone());
    // Assert the geometry before mutating anything: native blocks need not be
    // OS pages, and a seemingly large array may still fit in its first block.
    let last_at = fixture.pointer.file_offset() as usize
        + OUTER_BYTES
        + size_of::<TxArrayHeader>()
        + last * VALUE_BYTES;
    let block = u32::try_from(last_at / BLOCK_SIZE)?;
    assert_ne!(block, fixture.marker.data_block);
    {
        let user = fixture.runtime.begin_user_transaction_region()?;
        let scope = reader.scope(&user)?;
        let record = scope.resolve(fixture.pointer)?;
        assert_eq!(
            record.read(ObjectRead::ArrayElement(last))?,
            expected_i32(17)
        );
    }
    assert_no_leases(&fixture.runtime);
    let mut native = fixture.native();
    let prefix = native.view().read(0, 48)?;
    let table = u32::from_le_bytes(prefix[12..16].try_into().unwrap()) as usize * BLOCK_SIZE;
    let mut meta = native.view().block_meta(block)?;
    assert_eq!(meta.chunk_start, fixture.marker.chunk_start_block);
    meta.generation += 1;
    native.write(
        table + block as usize * meta.as_bytes().len(),
        &meta.as_bytes(),
    )?;
    let user = fixture.runtime.begin_user_transaction_region()?;
    {
        let scope = reader.scope(&user)?;
        let read = scope
            .resolve(fixture.pointer)
            .and_then(|record| record.read(ObjectRead::ArrayElement(last)));
        assert!(
            read.is_err(),
            "a valid initial block cannot authenticate an unvisited distant block"
        );
    }
    assert_no_leases(&fixture.runtime);
    Ok(())
}

#[derive(Debug)]
struct BlockProofCountingSource {
    source: Arc<dyn MappedRegionSource>,
    metadata_at: usize,
    metadata_len: usize,
    reads: Arc<AtomicU64>,
}

impl MappedRegionSource for BlockProofCountingSource {
    fn storage_coordination_key(&self) -> Result<StorageCoordinationKey> {
        self.source.storage_coordination_key()
    }

    fn storage_coordination_key_for_range(
        &self,
        offset: usize,
        len: usize,
    ) -> Result<Option<(StorageCoordinationKey, usize)>> {
        self.source.storage_coordination_key_for_range(offset, len)
    }

    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        callback: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        if offset == self.metadata_at && len == self.metadata_len {
            self.reads.fetch_add(1, Ordering::Relaxed);
        }
        self.source.with_mapped_slice(offset, len, callback)
    }
}

#[test]
fn bounded_block_proof_cache_reuses_then_revalidates_an_evicted_block() -> Result<()> {
    let elements = (7 * BLOCK_SIZE / VALUE_BYTES) + 1;
    let fixture = Fixture::new(ObjectPayload::Array(vec![ObjectValue::I32(17); elements]));
    let payload_at =
        fixture.pointer.file_offset() as usize + OUTER_BYTES + size_of::<TxArrayHeader>();
    let first_block = payload_at / BLOCK_SIZE;
    let index_in_block = |block: usize| {
        let index = (block * BLOCK_SIZE + 64 - payload_at).div_ceil(VALUE_BYTES);
        let at = payload_at + index * VALUE_BYTES;
        assert!(index < elements);
        assert_eq!(at / BLOCK_SIZE, block);
        assert_eq!((at + VALUE_BYTES - 1) / BLOCK_SIZE, block);
        index
    };
    let target_block = first_block + 1;
    let target_index = index_in_block(target_block);
    let prefix = fixture.space.view().read(0, 48)?;
    let table = u32::from_le_bytes(prefix[12..16].try_into().unwrap()) as usize * BLOCK_SIZE;
    let metadata_len = fixture
        .space
        .view()
        .block_meta(u32::try_from(target_block)?)?
        .as_bytes()
        .len();
    let reads = Arc::new(AtomicU64::new(0));
    let strict = DirectAddressSpace(Arc::new(AddressSpace {
        backend: fixture.space.0.backend.clone(),
        source: Arc::new(BlockProofCountingSource {
            source: fixture.space.0.source.clone(),
            metadata_at: table + target_block * metadata_len,
            metadata_len,
            reads: reads.clone(),
        }),
        storage_key: fixture.space.0.storage_key.clone(),
        incarnation: fixture.space.0.incarnation,
        runtime: fixture.runtime.clone(),
        counters: ReadCounters::default(),
    }));
    let reader = DirectUserAddressSpace::from_strict(strict);
    let user = fixture.runtime.begin_user_transaction_region()?;
    {
        let scope = reader.scope(&user)?;
        let record = scope.resolve(fixture.pointer)?;
        assert_eq!(reader.counters().resolved, 1);
        assert_eq!(
            reads.load(Ordering::Relaxed),
            0,
            "chosen block must be beyond framing reads"
        );
        assert_eq!(
            record.read(ObjectRead::ArrayElement(target_index))?,
            expected_i32(17)
        );
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        assert_eq!(
            record.read(ObjectRead::ArrayElement(target_index))?,
            expected_i32(17)
        );
        assert_eq!(
            reads.load(Ordering::Relaxed),
            1,
            "an immediate revisit should reuse its post-pin proof"
        );
        // More distinct blocks than the bounded proof cache can retain. No
        // storage mutation: eviction must trigger validation, not stale facts.
        for relative in 2..=6 {
            assert_eq!(
                record.read(ObjectRead::ArrayElement(index_in_block(
                    first_block + relative
                )))?,
                expected_i32(17)
            );
        }
        assert_eq!(
            record.read(ObjectRead::ArrayElement(target_index))?,
            expected_i32(17)
        );
        assert_eq!(
            reads.load(Ordering::Relaxed),
            2,
            "evicted block needs a fresh native metadata callback"
        );
        assert_eq!(
            reader.counters().resolved,
            1,
            "projected reads must not resolve the original record again"
        );
    }
    assert_no_leases(&fixture.runtime);
    Ok(())
}
