//! A reserved raw-copy range stays beyond the data tail until fully initialized.
use super::*;
const COPY_DATA_STREAM: u32 = 0x5fff_fffb;

macro_rules! raw_copy_methods {
    ($region:ty) => {
        impl $region {
            #[cfg(test)]
            pub(crate) fn force_gc_stream_rollover_for_test(
                &mut self,
                stream: u32,
                logs: bool,
                data: bool,
            ) -> Result<()> {
                if logs {
                    let state = self.streams.get(&stream).copied().unwrap_or_default();
                    if let Some(old) = state.current_log_block_start {
                        let h = self.log_block_header(old)?;
                        if h.entry_count > 0 {
                            let entry = self.view().log_block_entry(old, h.entry_count - 1)?;
                            ensure!(
                                entry.validate_crc32() && entry.tx_meta & 1 != 0,
                                "test rollover requires closed log tail"
                            );
                        }
                    }
                    let block = self.alloc_log_block(stream, state.next_log_block_seq)?;
                    self.flush_log_block(block)?;
                }
                if data {
                    let stream = 0x4000_0000 | stream;
                    let state = self.streams.get(&stream).copied().unwrap_or_default();
                    let chunk = self.alloc_data_chunk_for_kind(
                        stream,
                        state.next_data_chunk_seq,
                        BlockKind::ObjectData,
                        65536,
                    )?;
                    self.flush_data_chunk(chunk)?;
                }
                self.fence()?;
                self.refresh_from_image()?;
                Ok(())
            }
            pub(crate) fn gc_reserve_copy_extent(
                &mut self,
                len: u32,
            ) -> Result<(u32, u32, u32, u32)> {
                ensure!(
                    (56..=65536).contains(&len),
                    "GC raw copy exceeds 64 KiB encoded-record cap"
                );
                let mut state = self
                    .streams
                    .get(&COPY_DATA_STREAM)
                    .copied()
                    .unwrap_or_default();
                let current = match state.current_data_chunk_start {
                    Some(block) => {
                        let header = self.data_chunk_header(block)?;
                        if self.chunk_remaining_capacity(header)? >= len as usize {
                            Some(block)
                        } else {
                            None
                        }
                    }
                    None => None,
                };
                let chunk = if let Some(block) = current {
                    block
                } else {
                    let next = state
                        .next_data_chunk_seq
                        .checked_add(1)
                        .context("GC copy chunk sequence exhausted")?;
                    let block = self.alloc_data_chunk_for_kind(
                        COPY_DATA_STREAM,
                        state.next_data_chunk_seq,
                        BlockKind::ObjectData,
                        len as usize,
                    )?;
                    state.next_data_chunk_seq = next;
                    state.current_data_chunk_start = Some(block);
                    self.streams.insert(COPY_DATA_STREAM, state);
                    block
                };
                let header = self.data_chunk_header(chunk)?;
                let at = self.chunk_tail_offset(header)?;
                let generation = self.block_generation(chunk)?;
                self.flush(chunk as usize * BLOCK_SIZE, size_of::<DataChunkHeader>())?;
                self.fence()?;
                Ok((
                    chunk,
                    chunk + (at / BLOCK_SIZE) as u32,
                    (at % BLOCK_SIZE) as u32,
                    generation,
                ))
            }

            fn gc_check_copy_extent(
                &self,
                chunk: u32,
                generation: u32,
                block: u32,
                offset: u32,
                len: u32,
            ) -> Result<(DataChunkHeader, usize)> {
                ensure!(
                    len <= 65536 && block >= chunk && (offset as usize) < BLOCK_SIZE,
                    "invalid GC copy extent"
                );
                let meta = self.block_meta(chunk)?;
                let header = self.data_chunk_header(chunk)?;
                ensure!(
                    meta.is_active_or_sealed()?
                        && meta.kind()? == BlockKind::ObjectData
                        && meta.generation == generation
                        && meta.chunk_start == chunk
                        && meta.chunk_blocks <= 16
                        && header.stream_id == COPY_DATA_STREAM,
                    "GC copy destination generation mismatch"
                );
                let at = (block - chunk) as usize * BLOCK_SIZE + offset as usize;
                ensure!(
                    at == self.chunk_tail_offset(header)?
                        && at + len as usize <= self.chunk_capacity_bytes(header)?,
                    "GC copy destination tail changed"
                );
                Ok((header, at))
            }

            pub(crate) fn gc_write_copy_extent(
                &mut self,
                chunk: u32,
                generation: u32,
                block: u32,
                offset: u32,
                len: u32,
                at: usize,
                bytes: &[u8],
            ) -> Result<()> {
                self.gc_check_copy_extent(chunk, generation, block, offset, len)?;
                ensure!(
                    !bytes.is_empty()
                        && bytes.len() <= 4096
                        && at
                            .checked_add(bytes.len())
                            .is_some_and(|end| end <= len as usize),
                    "GC raw copy increment exceeds range"
                );
                let absolute = block as usize * BLOCK_SIZE + offset as usize + at;
                self.write(absolute, bytes)?;
                self.flush(absolute, bytes.len())?;
                self.fence()
            }

            pub(crate) fn gc_finish_copy_extent(
                &mut self,
                chunk: u32,
                generation: u32,
                block: u32,
                offset: u32,
                len: u32,
            ) -> Result<()> {
                let (mut header, at) =
                    self.gc_check_copy_extent(chunk, generation, block, offset, len)?;
                let end = at + len as usize;
                header.tail_block_delta = (end / BLOCK_SIZE) as u32;
                header.tail_in_block = (end % BLOCK_SIZE) as u32;
                self.write_data_chunk_header(chunk, header)?;
                self.flush(chunk as usize * BLOCK_SIZE, size_of::<DataChunkHeader>())?;
                self.fence()
            }
        }
    };
}
raw_copy_methods!(FileBackedMemoryBlockRegion);
raw_copy_methods!(DaxPmemBlockRegion);
