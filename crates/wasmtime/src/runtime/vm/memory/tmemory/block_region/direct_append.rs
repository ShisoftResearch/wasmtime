//! Reservations contain only native allocation metadata until the caller has
//! serialized the graph against all assigned destinations. Empty framed chunks
//! survive abandonment and consume their stream sequences even without an LP.
//! As with ordinary native append, the caller admits each call: a
//! publication's under its commit handle (commit admission; a new chunk is
//! allocated only inside arenas held locked, so aliases allocate apart), a
//! moving cycle's under exclusive maintenance. Serialization between the two
//! calls holds neither; the batch keeps its native mutation guard.
use super::*;

#[derive(Debug)]
struct ChunkClaim {
    block: u32,
    meta: BlockMeta,
    header: DataChunkHeader,
    /// Chunk-relative offset of the claim's first record: just after the
    /// header for a fresh chunk, the published tail for the current chunk.
    start: usize,
    end: usize,
}

#[cfg(test)]
std::thread_local! {
    static FRESH_DIRECT_CHUNKS: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

/// Test-only: while the guard lives, direct batches prepared on this thread
/// take fresh chunks instead of appending into the stream's current chunk,
/// the layout before 2026-11-28 (matrix finding F1). For tests whose subject
/// is the retirement of a chunk that holds only one object's dead versions:
/// with packing, a chunk retires only once every record in it is dead.
#[cfg(test)]
pub(crate) fn fresh_direct_chunks_on_this_thread_for_test() -> impl Drop {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            FRESH_DIRECT_CHUNKS.with(|flag| flag.set(self.0));
        }
    }
    Reset(FRESH_DIRECT_CHUNKS.with(|flag| flag.replace(true)))
}

#[inline(always)]
fn appends_into_current_chunk() -> bool {
    #[cfg(test)]
    if FRESH_DIRECT_CHUNKS.with(|flag| flag.get()) {
        return false;
    }
    true
}

/// Owned, single-use capability. Moving a backend is supported; independently
/// opening the same image does not grant ownership of this reservation.
#[derive(Debug)]
#[must_use]
pub(crate) struct DirectRecordBatch {
    mapping: Arc<FileBackedMappingInner>,
    incarnation: StorageIncarnation,
    backing: StorageCoordinationKey,
    stream: u32,
    state: StreamState,
    chunks: Vec<ChunkClaim>,
    locations: Vec<DataRecordLocation>,
    generations: Vec<u32>,
    lengths: Vec<usize>,
    // Exclude capture/GC and retain execution ownership throughout serialization.
    _mutation: Option<NativeMutationGuard>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    _preparation: Option<append_policy::capture::PreparationLiveGuard>,
}
impl DirectRecordBatch {
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(crate) fn retain_gc_preparation(
        &mut self,
        preparation: &PreparationExclusion,
    ) -> Result<()> {
        ensure!(
            self._preparation.is_none(),
            "direct batch already uses GC preparation"
        );
        self._preparation = Some(preparation.release_batch_mutation(&mut self._mutation)?);
        Ok(())
    }
    pub(crate) fn locations(&self) -> &[DataRecordLocation] {
        &self.locations
    }
    pub(crate) fn generations(&self) -> &[u32] {
        &self.generations
    }
}

macro_rules! direct_methods {
    ($region:ty, $($mapping:ident).+) => {
        impl $region {
            pub(crate) fn prepare_direct_records(
                &mut self, stream: StreamCursor, lengths: &[usize],
            ) -> Result<DirectRecordBatch> {
                let mutation = self.native_mutation_guard()?;
                ensure!(stream.stream_id >> 30 == 1, "direct records require an object data stream");
                self.policy_check_data_kind(stream.stream_id, BlockKind::ObjectData)?;
                self.policy_before_append(stream.stream_id)?;
                for &len in lengths {
                    ensure!(len >= size_of::<TxDataRecordHeader>() && len % 4 == 0 && u32::try_from(len).is_ok(),
                        "invalid direct record length");
                }
                let mut state = *self.streams.get(&stream.stream_id).context("direct stream is not allocated")?;
                if let Some(block) = state.current_data_chunk_start {
                    let meta = self.block_meta(block)?;
                    ensure!(data_chunk_is_current_stream_tail(&state, stream.stream_id, block,
                        BlockKind::ObjectData, meta, self.current_block_meta(block)?, self.data_chunk_header(block)?)?,
                        "direct stream tail is stale; refresh before prepare");
                }
                let mut batch = DirectRecordBatch {
                    mapping: self.$($mapping).+.inner.clone(),
                    incarnation: self.storage_incarnation()?, backing: self.storage_coordination_key()?, stream: stream.stream_id, state,
                    chunks: Vec::new(), locations: Vec::with_capacity(lengths.len()),
                    generations: Vec::with_capacity(lengths.len()), lengths: lengths.to_vec(),
                    _mutation: Some(mutation),
                    #[cfg(feature="transaction-gc-offset-moving")]
                    _preparation:None,
                };
                let mut first = 0;
                // Append the leading records into the stream's current chunk
                // when they fit, as an ordinary data append does (Zero on
                // offsets took a fresh chunk, a block, per commit: a 4,096-
                // block log held about 4,090 commits). Crash consistency is
                // the fresh chunk's: bytes past the header's published tail
                // are not part of the chunk, the write persists the bodies
                // and fences before it publishes the new tail, and an
                // abandoned reservation leaves the tail where it was, so the
                // next batch overwrites the same bytes before publishing past
                // them. The tail check above proved this chunk is the
                // stream's current ObjectData tail.
                // A multi-block chunk is an oversized record's allocation of its
                // own: nothing is packed after it, so it retires (and its
                // extent is reused) with that record alone.
                let mut current = None;
                if let Some(block) = state.current_data_chunk_start.filter(|_| appends_into_current_chunk()) {
                    let meta = self.current_block_meta(block)?;
                    if meta.chunk_blocks == 1 {
                        current = Some((block, meta));
                    }
                }
                if let Some((block, meta)) = current {
                    let header = self.data_chunk_header(block)?;
                    let tail = usize::try_from(header.tail_block_delta)?
                        .checked_mul(BLOCK_SIZE)
                        .and_then(|offset| offset.checked_add(header.tail_in_block as usize))
                        .context("direct chunk tail overflow")?;
                    let capacity = usize::try_from(meta.chunk_blocks)?
                        .checked_mul(BLOCK_SIZE)
                        .context("direct chunk capacity overflow")?;
                    ensure!(tail >= size_of::<DataChunkHeader>() && tail <= capacity,
                        "invalid direct chunk tail");
                    let mut end = tail;
                    let mut fit = 0;
                    while fit < lengths.len()
                        && end.checked_add(lengths[fit]).is_some_and(|n| n <= capacity)
                    {
                        end += lengths[fit];
                        fit += 1;
                    }
                    if fit > 0 {
                        ensure!(meta.generation <= crate::runtime::transaction::direct_address::MAX_DIRECT_GENERATION,
                            "direct generation exceeds codec capacity");
                        let mut at = tail;
                        for &len in &lengths[..fit] {
                            batch.locations.push(DataRecordLocation {
                                chunk_start_block: block,
                                data_block: block.checked_add(u32::try_from(at / BLOCK_SIZE)?).context("direct address overflow")?,
                                data_offset: u32::try_from(at % BLOCK_SIZE)?,
                            });
                            batch.generations.push(meta.generation);
                            at = at.checked_add(len).context("direct record end overflow")?;
                        }
                        batch.chunks.push(ChunkClaim { block, meta, header, start: tail, end });
                        first = fit;
                    }
                }
                while first < lengths.len() {
                    // Pack small records into a block. Oversized records receive
                    // a contiguous native large-object allocation of their own.
                    let mut last = first + 1;
                    let mut bytes = lengths[first];
                    while last < lengths.len() && bytes.checked_add(lengths[last])
                        .is_some_and(|n| n <= BLOCK_SIZE - size_of::<DataChunkHeader>()) {
                        bytes += lengths[last];
                        last += 1;
                    }
                    let next = state.next_data_chunk_seq.checked_add(1).context("direct stream sequence exhausted")?;
                    let block = self.alloc_data_chunk_for_kind(stream.stream_id, state.next_data_chunk_seq,
                        BlockKind::ObjectData, bytes)?;
                    // Advance RAM before any further fallible link operation.
                    // The empty header and Active metadata already persist the
                    // sequence, including if preparation fails here.
                    let previous = state.current_data_chunk_start;
                    state.next_data_chunk_seq = next;
                    state.current_data_chunk_start = Some(block);
                    self.streams.insert(stream.stream_id, state);
                    if let Some(previous) = previous {
                        let mut header = self.data_chunk_header(previous)?;
                        header.next_chunk = block;
                        self.write_data_chunk_header(previous, header)?;
                        self.flush(previous as usize * BLOCK_SIZE, size_of::<DataChunkHeader>())?;
                        self.fence()?;
                        if let Some(claim) = batch.chunks.last_mut() { claim.header = header; }
                    }
                    let header = self.data_chunk_header(block)?;
                    let meta = self.current_block_meta(block)?;
                    ensure!(meta.generation <= crate::runtime::transaction::direct_address::MAX_DIRECT_GENERATION, "direct generation exceeds codec capacity");
                    let mut at = size_of::<DataChunkHeader>();
                    for &len in &lengths[first..last] {
                        batch.locations.push(DataRecordLocation {
                            chunk_start_block: block,
                            data_block: block.checked_add(u32::try_from(at / BLOCK_SIZE)?).context("direct address overflow")?,
                            data_offset: u32::try_from(at % BLOCK_SIZE)?,
                        });
                        batch.generations.push(meta.generation);
                        at = at.checked_add(len).context("direct record end overflow")?;
                    }
                    batch.chunks.push(ChunkClaim { block, meta, header, start: size_of::<DataChunkHeader>(), end: at });
                    first = last;
                }
                batch.state = state;
                Ok(batch)
            }

            pub(crate) fn write_direct_records(
                &mut self, batch: DirectRecordBatch, records: &[Vec<u8>],
            ) -> Result<Vec<DataRecordLocation>> {
                let _mutation = self.native_mutation_guard()?;
                ensure!(Arc::ptr_eq(&batch.mapping, &self.$($mapping).+.inner), "foreign direct reservation");
                ensure!(batch.backing == self.storage_coordination_key()?, "direct backing changed");
                ensure!(batch.incarnation == self.storage_incarnation()?, "direct storage incarnation changed");
                self.policy_before_append(batch.stream)?;
                ensure!(self.streams.get(&batch.stream) == Some(&batch.state), "stale direct stream reservation");
                ensure!(records.len() == batch.lengths.len(), "direct record count mismatch");
                // Validate the WHOLE batch before any payload write, including
                // spans not containing a record's first byte.
                for (record, &len) in records.iter().zip(&batch.lengths) {
                    ensure!(record.len() == len, "direct record length mismatch");
                    ensure!(block_kind_for_data_record(record)? == BlockKind::ObjectData, "direct record kind mismatch");
                    let header = TxDataRecordHeader::from_bytes(&record[..size_of::<TxDataRecordHeader>()])?;
                    ensure!(header.role()? == TxDataRecordRole::TObjectPub, "direct records require TObjectPub");
                    let domain = super::super::packed_granule_domain(header.logical_id)?;
                    ensure!(matches!(domain, PackedGranuleDomain::TStruct | PackedGranuleDomain::TArray)
                        && domain as u16 == header.kind, "direct records require object kinds");
                    let object_len = size_of::<TxDataRecordHeader>()
                        .checked_add(header.payload_len as usize).context("direct object length overflow")?;
                    if object_len != len {
                        use crate::runtime::transaction::persist::direct_chain_format::{AUX_ALLOCATION_BYTES, metadata};
                        ensure!(object_len.checked_add(AUX_ALLOCATION_BYTES) == Some(len)
                            && metadata(record)?.is_some(), "direct version allocation framing mismatch");
                    }
                }
                for claim in &batch.chunks {
                    ensure!(self.data_chunk_header(claim.block)? == claim.header, "stale direct chunk header");
                    for block in claim.block..claim.block.checked_add(claim.meta.chunk_blocks).context("direct span overflow")? {
                        ensure!(self.current_block_meta(block)? == claim.meta && self.block_meta(block)? == claim.meta,
                            "stale direct allocation generation");
                    }
                }
                for (record, at) in records.iter().zip(&batch.locations) {
                    #[cfg(test)]
                    let _io_class = io_measurement::classify(io_measurement::WriteClass::RecordAppend);
                    self.write(at.data_block as usize * BLOCK_SIZE + at.data_offset as usize, record)?;
                }
                // Persist record bodies before exposing any tail. An interrupted
                // write leaves valid empty chunks or complete parseable chunks.
                for claim in &batch.chunks {
                    self.flush(claim.block as usize * BLOCK_SIZE + claim.start, claim.end - claim.start)?;
                }
                self.fence()?;
                for claim in &batch.chunks {
                    let mut header = claim.header;
                    header.tail_block_delta = u32::try_from(claim.end / BLOCK_SIZE)?;
                    header.tail_in_block = u32::try_from(claim.end % BLOCK_SIZE)?;
                    self.write_data_chunk_header(claim.block, header)?;
                    self.flush(claim.block as usize * BLOCK_SIZE, size_of::<DataChunkHeader>())?;
                }
                self.fence()?;
                Ok(batch.locations)
            }
        }
    };
}
direct_methods!(FileBackedMemoryBlockRegion, mapping);
direct_methods!(DaxPmemBlockRegion, mapping.mapping);

#[cfg(all(test, feature = "transaction-address-offset"))]
mod tests {
    use super::*;
    use crate::runtime::transaction::direct_address::{DirectRef, PersistentDirectRef};
    use crate::runtime::transaction::persist::{PendingPublication, encode_data_record};

    fn region() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
        let dir = tempfile::tempdir().unwrap();
        let region =
            FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("direct"), 24).unwrap();
        (dir, region)
    }
    fn record(id: u64, edge: u64) -> Vec<u8> {
        let mut payload = encode_object_record_for_recovery(
            id,
            1,
            ObjectKind::Struct as u16,
            1,
            &ObjectPayload::Struct(vec![ObjectValue::I64(edge as i64)]),
        )
        .unwrap();
        let slot = payload.len() - 20;
        payload[slot..slot + 4].copy_from_slice(&9u32.to_le_bytes());
        payload[slot + 12..slot + 20].copy_from_slice(
            &(if edge == 0 {
                0u64
            } else {
                if id == 1 { 3u64 } else { 2u64 }
            })
            .to_le_bytes(),
        );
        encode_data_record(
            &PendingPublication::persistent_object(PackedGranuleDomain::TStruct, id, 1, 1, payload)
                .unwrap(),
        )
        .unwrap()
    }
    fn offset(at: DataRecordLocation) -> usize {
        at.data_block as usize * BLOCK_SIZE + at.data_offset as usize
    }

    #[test]
    fn direct_append_cyclic_two_records_real_region() {
        let (_dir, mut region) = region();
        let _measurement = io_measurement::begin();
        let stream = region.stream_cursor(0x4000_0001);
        let len = record(1, 0).len();
        let batch = region.prepare_direct_records(stream, &[len, len]).unwrap();
        assert_eq!(
            batch.locations()[0].chunk_start_block,
            batch.locations()[1].chunk_start_block
        );
        assert_eq!(
            io_measurement::snapshot().by_class[io_measurement::WriteClass::RecordAppend as usize]
                .write_attempted_calls,
            0
        );
        let locations = batch.locations().to_vec();
        let targets: Vec<_> = batch
            .locations()
            .iter()
            .zip(batch.generations())
            .map(|(&at, &generation)| {
                PersistentDirectRef::new(offset(at) as u64, generation)
                    .unwrap()
                    .as_raw()
            })
            .collect();
        let records = vec![record(1, targets[1]), record(2, targets[0])];
        // Preparation has only empty framing, never a placeholder record.
        let header = region
            .data_chunk_header(locations[0].chunk_start_block)
            .unwrap();
        assert_eq!(
            region.chunk_tail_offset(header).unwrap(),
            size_of::<DataChunkHeader>()
        );
        assert_eq!(
            region.write_direct_records(batch, &records).unwrap(),
            locations
        );
        let io = io_measurement::snapshot();
        let writes = io.by_class[io_measurement::WriteClass::RecordAppend as usize];
        assert_eq!(writes.write_successful_calls, 2);
        assert_eq!(writes.write_successful_bytes, (len * 2) as u64);
        assert!(io.write_adjacent_transitions >= 1);
        for (index, &at) in locations.iter().enumerate() {
            let bytes = region.read(offset(at), len).unwrap();
            assert_eq!(bytes, records[index]);
            let edge = u64::from_le_bytes(bytes[len - 16..len - 8].try_into().unwrap());
            assert_eq!(
                DirectRef::decode_durable(edge).unwrap(),
                DirectRef::decode_durable(targets[1 - index]).unwrap()
            );
        }
    }

    #[test]
    fn direct_append_dead_reservation_reopen_consumes_sequences() {
        let (dir, mut region) = region();
        let stream = region.stream_cursor(0x4000_0002);
        let bytes = record(1, 0);
        // Force two chunks, both empty on disk when the reservation dies.
        let batch = region
            .prepare_direct_records(stream, &[BLOCK_SIZE, bytes.len()])
            .unwrap();
        let claims: Vec<_> = batch
            .chunks
            .iter()
            .map(|c| (c.block, c.header.chunk_seq))
            .collect();
        drop(batch);
        drop(region);
        let mut region =
            FileBackedMemoryBlockRegion::open_for_test(&dir.path().join("direct")).unwrap();
        for &(block, sequence) in &claims {
            let header = region.data_chunk_header(block).unwrap();
            assert_eq!(header.chunk_seq, sequence);
            assert_eq!(
                region.chunk_tail_offset(header).unwrap(),
                size_of::<DataChunkHeader>()
            );
        }
        let stream = region.stream_cursor(0x4000_0002);
        let batch = region
            .prepare_direct_records(stream, &[bytes.len()])
            .unwrap();
        // The dead reservation's last chunk is the stream's current chunk,
        // empty: the next batch appends into it at its header tail (F1).
        assert_eq!(batch.chunks[0].header.chunk_seq, claims.last().unwrap().1);
        assert_eq!(batch.locations()[0].chunk_start_block, claims.last().unwrap().0);
        region.write_direct_records(batch, &[bytes]).unwrap();
        drop(region);
        let region =
            FileBackedMemoryBlockRegion::open_for_test(&dir.path().join("direct")).unwrap();
        let inventory = ControlPhysicalInventory::scan(&region.view(), 0).unwrap();
        assert_eq!(inventory.streams[&2].object_chunks.len(), 2);
        assert!(
            recover_region_part(
                &region.view(),
                TypeLayoutRegistry::default(),
                crate::runtime::vm::RecoveryOptions::default(),
                0
            )
            .is_ok()
        );
    }

    #[test]
    fn direct_append_same_stream_append_refuses_before_touching_payload() {
        let (_dir, mut region) = region();
        let stream = region.stream_cursor(0x4000_0003);
        let accepted = record(1, 42);
        let batch = region
            .prepare_direct_records(stream, &[accepted.len(), accepted.len()])
            .unwrap();
        let at = batch.locations()[0];
        let mut alias =
            FileBackedMemoryBlockRegion::open_for_test(&region.mapping.inner.path).unwrap();
        let alias_stream = alias.stream_cursor(0x4000_0003);
        let appended = alias.append_data_record(alias_stream, &accepted).unwrap();
        assert_eq!(at, appended);
        let before = region.read(offset(at), accepted.len() * 2).unwrap();
        assert!(
            region
                .write_direct_records(batch, &[record(2, 0), record(3, 0)])
                .is_err()
        );
        assert_eq!(region.read(offset(at), accepted.len() * 2).unwrap(), before);
        assert_eq!(&before[..accepted.len()], &accepted);
    }

    #[test]
    fn direct_append_foreign_mapping_and_stale_generation_refused() {
        let (dir, mut region) = region();
        let stream = region.stream_cursor(0x4000_0004);
        let bytes = record(1, 0);
        let batch = region
            .prepare_direct_records(stream, &[bytes.len()])
            .unwrap();
        let mut foreign =
            FileBackedMemoryBlockRegion::open_for_test(&dir.path().join("direct")).unwrap();
        assert!(
            foreign
                .write_direct_records(batch, &[bytes.clone()])
                .is_err()
        );
        let batch = region
            .prepare_direct_records(stream, &[bytes.len()])
            .unwrap();
        let claim = &batch.chunks[0];
        let block = claim.block;
        let mut meta = claim.meta;
        meta.generation += 1;
        region.write_block_meta(block as usize, meta).unwrap();
        let before = region
            .read(block as usize * BLOCK_SIZE, BLOCK_SIZE)
            .unwrap();
        assert!(region.write_direct_records(batch, &[bytes]).is_err());
        assert_eq!(
            region
                .read(block as usize * BLOCK_SIZE, BLOCK_SIZE)
                .unwrap(),
            before
        );
    }

    #[test]
    fn direct_append_full_preflight_and_other_stream_allocation() {
        let (_dir, mut region) = region();
        let stream = region.stream_cursor(0x4000_0005);
        let bytes = record(1, 0);
        for invalid in [
            vec![bytes.clone()],
            vec![bytes.clone(), vec![0; bytes.len()]],
            vec![bytes.clone(), vec![0; bytes.len() + 4]],
        ] {
            let batch = region
                .prepare_direct_records(stream, &[bytes.len(), bytes.len()])
                .unwrap();
            let at = batch.locations()[0];
            let before = region.read(offset(at), bytes.len() * 2).unwrap();
            assert!(region.write_direct_records(batch, &invalid).is_err());
            assert_eq!(region.read(offset(at), bytes.len() * 2).unwrap(), before);
        }
        let batch = region
            .prepare_direct_records(stream, &[bytes.len(), bytes.len()])
            .unwrap();
        let locations = batch.locations().to_vec();
        let other = region.stream_cursor(0x4000_0006);
        region.append_data_record(other, &bytes).unwrap();
        let actual = region
            .write_direct_records(batch, &[bytes.clone(), bytes.clone()])
            .unwrap();
        assert_eq!(actual, locations);
        assert_eq!(offset(actual[1]), offset(actual[0]) + bytes.len());
    }
    #[test]
    fn direct_append_interrupted_payload_leaves_empty_parseable_tail() {
        let (dir, mut region) = region();
        let stream = region.stream_cursor(0x4000_0007);
        let bytes = record(1, 0);
        let batch = region
            .prepare_direct_records(stream, &[bytes.len(), bytes.len()])
            .unwrap();
        let chunk = batch.locations()[0].chunk_start_block;
        let fault = inject_mapping_io_fault(
            region.storage_coordination_key().unwrap(),
            MappingIoFaultKind::Write,
            2,
            MappingIoFaultTiming::Before,
        );
        assert!(
            region
                .write_direct_records(batch, &[bytes.clone(), bytes.clone()])
                .is_err()
        );
        drop(fault);
        drop(region);
        let mut region =
            FileBackedMemoryBlockRegion::open_for_test(&dir.path().join("direct")).unwrap();
        let header = region.data_chunk_header(chunk).unwrap();
        assert_eq!(
            region.chunk_tail_offset(header).unwrap(),
            size_of::<DataChunkHeader>()
        );
        let stream = region.stream_cursor(0x4000_0007);
        let next = region
            .prepare_direct_records(stream, &[bytes.len()])
            .unwrap();
        // The interrupted chunk is still the stream's current chunk with its
        // tail at the header: the next batch overwrites the torn bytes there
        // and publishes past them only after they persist (F1).
        assert_eq!(next.chunks[0].header.chunk_seq, header.chunk_seq);
        assert_eq!(next.locations()[0].chunk_start_block, chunk);
        region.write_direct_records(next, &[bytes]).unwrap();
        assert!(
            recover_region_part(
                &region.view(),
                TypeLayoutRegistry::default(),
                crate::runtime::vm::RecoveryOptions::default(),
                0
            )
            .is_ok()
        );
    }

    #[test]
    fn direct_append_dax_research_uses_native_allocator() {
        let mut region = DaxPmemBlockRegion::new_research(16).unwrap();
        let stream = region.stream_cursor(0x4000_0008);
        let bytes = record(1, 0);
        let batch = region
            .prepare_direct_records(stream, &[bytes.len(), bytes.len()])
            .unwrap();
        let at = batch.locations().to_vec();
        region
            .write_direct_records(batch, &[bytes.clone(), bytes.clone()])
            .unwrap();
        for location in at {
            assert_eq!(region.read(offset(location), bytes.len()).unwrap(), bytes);
        }
    }
    #[test]
    fn direct_append_generation_exhaustion_is_permanent_across_reopen() {
        let (dir, mut region) = region();
        let cap = crate::runtime::transaction::direct_address::MAX_DIRECT_GENERATION;
        let first = reserved_metadata_blocks(region.num_blocks()).unwrap();
        for block in first..region.num_blocks() {
            let mut retired = BlockMeta::active(
                BlockKind::ObjectData,
                if block == first { cap - 1 } else { cap },
                0x4000_0009,
                block as u32,
                1,
            );
            retired.state = BlockState::Retired as u8;
            region.write_block_meta(block, retired).unwrap();
        }
        region
            .flush_block_meta_range(first, region.num_blocks() - first)
            .unwrap();
        region.fence().unwrap();
        let stream = region.stream_cursor(0x4000_0009);
        let bytes = record(1, 0);
        let batch = region
            .prepare_direct_records(stream, &[bytes.len()])
            .unwrap();
        assert_eq!(batch.generations(), &[cap]);
        assert_eq!(batch.locations()[0].chunk_start_block, first as u32);
        region.write_direct_records(batch, &[bytes]).unwrap();
        let mut retired = region.current_block_meta(first as u32).unwrap();
        retired.state = BlockState::Retired as u8;
        region.write_block_meta(first, retired).unwrap();
        region.flush_block_meta_range(first, 1).unwrap();
        region.fence().unwrap();
        drop(region);
        for _ in 0..2 {
            let mut region =
                FileBackedMemoryBlockRegion::open_for_test(&dir.path().join("direct")).unwrap();
            let before = region.read(0, region.bytes_len()).unwrap();
            let _measurement = io_measurement::begin();
            assert!(region.alloc_chunk(1).is_err());
            assert!(region.alloc_chunk(2).is_err());
            assert_eq!(io_measurement::snapshot().write_attempted_calls, 0);
            assert_eq!(region.read(0, region.bytes_len()).unwrap(), before);
            for block in first..region.num_blocks() {
                let meta = region.current_block_meta(block as u32).unwrap();
                assert_eq!(meta.generation, cap);
                assert_eq!(meta.state().unwrap(), BlockState::Retired);
            }
        }
    }

    #[test]
    fn direct_append_all_native_reuse_checks_respect_codec_ceiling() {
        let cap = crate::runtime::transaction::direct_address::MAX_DIRECT_GENERATION;
        let free = BlockMeta {
            generation: cap + 1,
            ..BlockMeta::free()
        };
        assert_eq!(reusable_chunk_generation(&[free], 0, 1).unwrap(), None);
        let retired = BlockMeta {
            state: BlockState::Retired as u8,
            ..BlockMeta::active(BlockKind::ObjectData, cap, 0x4000_000a, 0, 2)
        };
        assert_eq!(
            reusable_chunk_generation(&[retired, retired], 0, 2).unwrap(),
            None
        );
        let mut memory = VMemoryBlockRegion::new(2).unwrap();
        memory.block_metas.fill(free);
        let before = memory.data.clone();
        assert!(memory.alloc_chunk(1).is_err());
        assert_eq!(memory.data, before);
        let mut dax = DaxPmemBlockRegion::new_research(2).unwrap();
        let first = reserved_metadata_blocks(dax.num_blocks()).unwrap();
        for block in first..dax.num_blocks() {
            dax.write_block_meta(block, free).unwrap();
        }
        let before = dax.read(0, dax.bytes_len()).unwrap();
        assert!(dax.alloc_chunk(1).is_err());
        assert!(dax.grow_linear_payload_to_blocks(3).is_err());
        assert_eq!(dax.read(0, dax.bytes_len()).unwrap(), before);
        // The linear extension must also preserve a retired exhausted span
        // when an earlier Free span has a still-encodable generation.
        dax.write_block_meta(first, BlockMeta::free()).unwrap();
        let exhausted = BlockMeta {
            state: BlockState::Retired as u8,
            ..BlockMeta::active(BlockKind::ObjectData, cap, 0, (first + 1) as u32, 1)
        };
        dax.write_block_meta(first + 1, exhausted).unwrap();
        let before = dax.read(0, dax.bytes_len()).unwrap();
        assert!(dax.grow_linear_payload_to_blocks(3).is_err());
        assert_eq!(dax.read(0, dax.bytes_len()).unwrap(), before);
    }
}
