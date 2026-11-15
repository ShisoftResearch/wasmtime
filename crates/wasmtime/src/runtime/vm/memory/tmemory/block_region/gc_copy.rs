//! Process-local ownership of one raw-copy extent under exclusive GC admission.
//! This enforces the existing single-copy protocol, not concurrent writers or
//! crash-durable reservations. Dropping/failed finish requires successful image
//! refresh before another reservation. Another independently opened backend is
//! outside this exclusive-owner contract; physical checks still reject stale
//! metadata before touching destination bytes.
use super::*;
use std::sync::Mutex;
const COPY_DATA_STREAM: u32 = 0x5fff_fffb;
const COPY_SYNC_WINDOW: usize = 32 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RawCopyExtent {
    pub(crate) chunk: u32,
    pub(crate) block: u32,
    pub(crate) offset: u32,
    pub(crate) generation: u32,
    pub(crate) len: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Claim {
    extent: RawCopyExtent,
    incarnation: StorageIncarnation,
    head: BlockMeta,
    sequence: u32,
    start: usize,
}

impl Claim {
    fn absolute(&self, at: usize) -> Result<usize> {
        (self.extent.block as usize)
            .checked_mul(BLOCK_SIZE)
            .and_then(|n| n.checked_add(self.extent.offset as usize))
            .and_then(|n| n.checked_add(at))
            .context("GC copy write address overflow")
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum SlotState {
    #[default]
    Idle,
    Reserving,
    Live(Claim),
    Abandoned,
}

#[derive(Debug, Default)]
pub(super) struct RawCopySlot(Mutex<SlotState>);

impl RawCopySlot {
    /// No GC copy claim exists, so an allocator rebuild has no claim to check.
    pub(super) fn is_idle(&self) -> Result<bool> {
        Ok(self.snapshot()? == SlotState::Idle)
    }
    fn snapshot(&self) -> Result<SlotState> {
        Ok(*self
            .0
            .lock()
            .map_err(|_| crate::format_err!("raw copy reservation slot poisoned"))?)
    }
    fn claim(slot: &Arc<Self>) -> Result<ClaimGuard> {
        let mut state = slot
            .0
            .lock()
            .map_err(|_| crate::format_err!("raw copy reservation slot poisoned"))?;
        ensure!(
            *state == SlotState::Idle,
            "raw copy already reserved or requires refresh after abandonment"
        );
        *state = SlotState::Reserving;
        Ok(ClaimGuard {
            slot: slot.clone(),
            armed: true,
        })
    }
}

struct ClaimGuard {
    slot: Arc<RawCopySlot>,
    armed: bool,
}
impl Drop for ClaimGuard {
    fn drop(&mut self) {
        if self.armed {
            *self.slot.0.lock().unwrap_or_else(|e| e.into_inner()) = SlotState::Abandoned;
        }
    }
}

#[derive(Debug)]
#[must_use = "an unfinished raw copy excludes new reservations until dropped and refreshed"]
pub(crate) struct RawCopyReservation {
    slot: Arc<RawCopySlot>,
    claim: Claim,
    written: usize,
    synced: usize,
    failed: bool,
    finished: bool,
    _preparation: Option<append_policy::capture::PreparationLiveGuard>,
}
impl RawCopyReservation {
    pub(crate) fn extent(&self) -> RawCopyExtent {
        self.claim.extent
    }
}
impl Drop for RawCopyReservation {
    fn drop(&mut self) {
        if !self.finished {
            // No I/O, allocation or automatic reuse of an uncertain range.
            *self.slot.0.lock().unwrap_or_else(|e| e.into_inner()) = SlotState::Abandoned;
        }
    }
}

macro_rules! raw_copy_methods {
    ($region:ty, $linux_file:expr) => {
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
            ) -> Result<RawCopyReservation> {
                ensure!(
                    len >= 56,
                    "GC raw copy record is shorter than fixed headers"
                );
                let preparation = self.preparation_live_guard()?;
                let mut guard = RawCopySlot::claim(&self.raw_copy_slot)?;
                let mut state = self
                    .streams
                    .get(&COPY_DATA_STREAM)
                    .copied()
                    .unwrap_or_default();
                let current = if let Some(block) = state.current_data_chunk_start {
                    let header = self.data_chunk_header(block)?;
                    ensure!(
                        data_chunk_is_current_stream_tail(
                            &state,
                            COPY_DATA_STREAM,
                            block,
                            BlockKind::ObjectData,
                            self.block_meta(block)?,
                            self.current_block_meta(block)?,
                            header
                        )?,
                        "GC raw copy current tail is stale; refresh before reserve"
                    );
                    self.gc_validate_copy_chunk(block, self.current_block_meta(block)?, true)?;
                    if self.chunk_remaining_capacity(header)? >= len as usize {
                        Some(block)
                    } else {
                        None
                    }
                } else {
                    None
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
                    // Allocation persisted the empty header before Active cells.
                    // No header mutation follows before the claim is installed.
                    state.next_data_chunk_seq = next;
                    state.current_data_chunk_start = Some(block);
                    self.streams.insert(COPY_DATA_STREAM, state);
                    block
                };
                let header = self.data_chunk_header(chunk)?;
                let start = self.chunk_tail_offset(header)?;
                let head = self.current_block_meta(chunk)?;
                let claim = Claim {
                    extent: RawCopyExtent {
                        chunk,
                        block: chunk
                            .checked_add(u32::try_from(start / BLOCK_SIZE)?)
                            .context("GC copy block address overflow")?,
                        offset: u32::try_from(start % BLOCK_SIZE)?,
                        generation: head.generation,
                        len,
                    },
                    incarnation: self.storage_incarnation()?,
                    head,
                    sequence: header.chunk_seq,
                    start,
                };
                self.gc_validate_raw_claim(&claim, true)?;
                if current.is_some() {
                    // Preserve synchronization for a previously allocated tail.
                    // Fresh allocation already fenced both framing and identity.
                    self.flush(chunk as usize * BLOCK_SIZE, size_of::<DataChunkHeader>())?;
                    self.fence()?;
                }
                *guard
                    .slot
                    .0
                    .lock()
                    .map_err(|_| crate::format_err!("raw copy reservation slot poisoned"))? =
                    SlotState::Live(claim);
                let token = RawCopyReservation {
                    slot: guard.slot.clone(),
                    claim,
                    written: 0,
                    synced: 0,
                    failed: false,
                    finished: false,
                    _preparation: preparation,
                };
                guard.armed = false;
                Ok(token)
            }

            fn gc_validate_copy_chunk(
                &self,
                chunk: u32,
                head: BlockMeta,
                full: bool,
            ) -> Result<()> {
                ensure!(
                    head.is_active_or_sealed()?
                        && head.kind()? == BlockKind::ObjectData
                        && head.chunk_start == chunk
                        && head.chunk_blocks > 0,
                    "GC copy destination allocation identity mismatch"
                );
                let end = u64::from(chunk)
                    .checked_add(u64::from(head.chunk_blocks))
                    .context("GC copy extent overflow")?;
                ensure!(
                    end <= self.num_blocks() as u64,
                    "GC copy chunk exceeds region"
                );
                if full {
                    // Synchronous allocation-metadata preflight, not a body CRC
                    // or bounded allocator-latency claim. Later increments check
                    // the actual spans they touch; finish checks the full extent.
                    for block in chunk..u32::try_from(end)? {
                        ensure!(
                            self.current_block_meta(block)? == head,
                            "GC copy physical span identity or generation mismatch"
                        );
                    }
                }
                Ok(())
            }

            fn gc_validate_raw_claim(&self, claim: &Claim, full: bool) -> Result<DataChunkHeader> {
                let r = claim.extent;
                ensure!(
                    self.storage_incarnation()? == claim.incarnation,
                    "GC copy storage incarnation changed"
                );
                let head = self.current_block_meta(r.chunk)?;
                ensure!(
                    head == claim.head && self.block_meta(r.chunk)? == head,
                    "GC copy destination generation changed"
                );
                self.gc_validate_copy_chunk(r.chunk, head, full)?;
                let header = self.data_chunk_header(r.chunk)?;
                ensure!(
                    header.magic == DATA_CHUNK_MAGIC
                        && header.stream_id == COPY_DATA_STREAM
                        && header.chunk_seq == claim.sequence
                        && header.next_chunk == NO_NEXT_BLOCK
                        && header.chunk_blocks == head.chunk_blocks,
                    "GC copy destination is not its original terminal chunk"
                );
                let state = self
                    .streams
                    .get(&COPY_DATA_STREAM)
                    .context("GC copy stream missing")?;
                ensure!(
                    state.current_data_chunk_start == Some(r.chunk)
                        && header.chunk_seq.checked_add(1) == Some(state.next_data_chunk_seq),
                    "GC copy stream selection or sequence changed"
                );
                let at = ((r
                    .block
                    .checked_sub(r.chunk)
                    .context("GC copy block precedes chunk")?) as usize)
                    .checked_mul(BLOCK_SIZE)
                    .and_then(|n| n.checked_add(r.offset as usize))
                    .context("GC copy relative offset overflow")?;
                let capacity = self.chunk_capacity_bytes(header)?;
                ensure!(
                    r.len >= 56
                        && (r.offset as usize) < BLOCK_SIZE
                        && at == claim.start
                        && at == self.chunk_tail_offset(header)?
                        && at
                            .checked_add(r.len as usize)
                            .is_some_and(|end| end <= capacity),
                    "GC copy destination tail or range changed"
                );
                Ok(header)
            }

            fn gc_validate_copy_token(
                &self,
                token: &RawCopyReservation,
                full: bool,
            ) -> Result<DataChunkHeader> {
                ensure!(
                    Arc::ptr_eq(&self.raw_copy_slot, &token.slot),
                    "raw copy token belongs to another backend"
                );
                ensure!(
                    !token.failed
                        && !token.finished
                        && self.raw_copy_slot.snapshot()? == SlotState::Live(token.claim),
                    "raw copy token is not active; drop and refresh before restart"
                );
                self.gc_validate_raw_claim(&token.claim, full)
            }

            pub(crate) fn gc_write_copy_extent(
                &mut self,
                token: &mut RawCopyReservation,
                at: usize,
                bytes: &[u8],
            ) -> Result<()> {
                let result = (|| {
                    ensure!(
                        at == token.written
                            && !bytes.is_empty()
                            && bytes.len() <= 4096
                            && at
                                .checked_add(bytes.len())
                                .is_some_and(|end| end <= token.claim.extent.len as usize),
                        "GC raw copy increment is out of order or exceeds range"
                    );
                    self.gc_validate_copy_token(token, token.written == 0)?;
                    let r = token.claim.extent;
                    let absolute = token.claim.absolute(at)?;
                    let last = absolute
                        .checked_add(bytes.len() - 1)
                        .context("GC copy write extent overflow")?
                        / BLOCK_SIZE;
                    for block in absolute / BLOCK_SIZE..=last {
                        ensure!(
                            self.current_block_meta(u32::try_from(block)?)? == token.claim.head,
                            "GC copy touched physical span generation changed"
                        );
                    }
                    {
                        #[cfg(test)]
                        let _io_class =
                            io_measurement::classify(io_measurement::WriteClass::RecordAppend);
                        self.write(absolute, bytes)?;
                    }
                    let written = at + bytes.len();
                    if $linux_file && r.len as usize > COPY_SYNC_WINDOW {
                        if written - token.synced >= COPY_SYNC_WINDOW {
                            self.flush(token.claim.absolute(token.synced)?, COPY_SYNC_WINDOW)?;
                            token.synced += COPY_SYNC_WINDOW;
                        }
                    } else {
                        self.flush(absolute, bytes.len())?;
                        if !$linux_file {
                            self.fence()?;
                        }
                        token.synced = written;
                    }
                    token.written = written;
                    Ok(())
                })();
                if result.is_err() {
                    token.failed = true;
                }
                result
            }

            pub(crate) fn gc_finish_copy_extent(
                &mut self,
                mut token: RawCopyReservation,
            ) -> Result<()> {
                let result =
                    (|| {
                        ensure!(
                            token.written == token.claim.extent.len as usize,
                            "GC raw copy reservation is incomplete"
                        );
                        let mut header = self.gc_validate_copy_token(&token, true)?;
                        let pending = token.written - token.synced;
                        if pending > 0 {
                            ensure!(
                                $linux_file && pending < COPY_SYNC_WINDOW,
                                "GC raw copy has an invalid unsynced suffix"
                            );
                            self.flush(token.claim.absolute(token.synced)?, pending)?;
                        }
                        let end = token
                            .claim
                            .start
                            .checked_add(token.claim.extent.len as usize)
                            .context("GC copy tail overflow")?;
                        header.tail_block_delta = u32::try_from(end / BLOCK_SIZE)?;
                        header.tail_in_block = u32::try_from(end % BLOCK_SIZE)?;
                        self.write_data_chunk_header(token.claim.extent.chunk, header)?;
                        self.flush(
                            token.claim.extent.chunk as usize * BLOCK_SIZE,
                            size_of::<DataChunkHeader>(),
                        )?;
                        self.fence()?;
                        *token.slot.0.lock().map_err(|_| {
                            crate::format_err!("raw copy reservation slot poisoned")
                        })? = SlotState::Idle;
                        token.finished = true;
                        Ok(())
                    })();
                if result.is_err() {
                    token.failed = true;
                }
                result
            }

            pub(super) fn gc_validate_live_copy_before_rebuild(&self) -> Result<()> {
                match self.raw_copy_slot.snapshot()? {
                    SlotState::Live(claim) => {
                        self.gc_validate_raw_claim(&claim, true)?;
                        Ok(())
                    }
                    SlotState::Reserving => {
                        bail!("raw copy reservation construction is in progress")
                    }
                    SlotState::Idle | SlotState::Abandoned => Ok(()),
                }
            }

            pub(super) fn gc_finish_copy_rebuild(&self) -> Result<()> {
                match self.raw_copy_slot.snapshot()? {
                    SlotState::Live(claim) => {
                        self.gc_validate_raw_claim(&claim, true)?;
                        Ok(())
                    }
                    SlotState::Reserving => {
                        bail!("raw copy reservation construction is in progress")
                    }
                    SlotState::Idle => Ok(()),
                    SlotState::Abandoned => {
                        // No token can write the abandoned range. The successful
                        // image rebuild provides a new cursor; scratch bytes or
                        // an unacknowledged raw tail never constitute authority.
                        *self.raw_copy_slot.0.lock().map_err(|_| {
                            crate::format_err!("raw copy reservation slot poisoned")
                        })? = SlotState::Idle;
                        Ok(())
                    }
                }
            }
        }
    };
}
// Linux MS_SYNC completes range writeback before raw-tail publication.
// DAX pairs each cache-line flush with a fence on the issuing thread.
raw_copy_methods!(FileBackedMemoryBlockRegion, cfg!(target_os = "linux"));
raw_copy_methods!(DaxPmemBlockRegion, false);

#[cfg(test)]
mod tests;
