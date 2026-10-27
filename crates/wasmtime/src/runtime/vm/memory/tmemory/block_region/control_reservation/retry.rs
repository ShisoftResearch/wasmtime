//! Exact retained-step replay. Initial writes and retries use ReservedWriteMode
//! to share the native initialization/append persistence sequence. Every retry
//! validates its immutable claim and physical preimage before writing.
use super::*;
use crate::runtime::transaction::persist::gc_control_writer::ControlPlannedRecord;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum ReservedWriteMode {
    Initial,
    Retry,
}

pub(crate) enum ControlRetryOutcome {
    ExtentInitialized,
    RecordPublished(NativeLogAppendReceipt),
}

pub(super) struct RetryExtentInputs {
    pub(super) state_before: StreamState,
    pub(super) previous_log: Option<(u32, LogBlockHeader)>,
    pub(super) previous_data: Option<(u32, DataChunkHeader)>,
}
fn before_claim(plan: &ControlRegionPlan, claim: ControlExtentClaim) -> Result<StreamState> {
    let mut state = plan
        .original_streams
        .get(&claim.stream)
        .copied()
        .unwrap_or_default();
    let index = plan
        .claims
        .iter()
        .position(|c| c.start == claim.start)
        .context("retry extent is not in immutable reservation")?;
    for previous in &plan.claims[..index] {
        if previous.stream != claim.stream {
            continue;
        }
        if previous.kind == BlockKind::Log {
            state.next_log_block_seq = previous
                .sequence
                .checked_add(1)
                .context("retry log sequence overflow")?;
            state.current_log_block_start = Some(previous.start);
        } else {
            state.next_data_chunk_seq = previous
                .sequence
                .checked_add(1)
                .context("retry data sequence overflow")?;
            state.current_data_chunk_start = Some(previous.start);
        }
    }
    Ok(state)
}
fn expected_meta(plan: &ControlRegionPlan, block: u32) -> Result<BlockMeta> {
    if let Some(claim) = plan.claims.iter().find(|c| c.start == block) {
        return Ok(BlockMeta::active(
            claim.kind,
            claim.generation,
            claim.stream,
            claim.start,
            claim.blocks,
        ));
    }
    plan.original_metas
        .get(block as usize)
        .copied()
        .context("retry predecessor outside immutable reservation snapshot")
}
fn empty_log(claim: ControlExtentClaim) -> LogBlockHeader {
    LogBlockHeader {
        magic: LOG_BLOCK_MAGIC,
        stream_id: claim.stream,
        block_seq: claim.sequence,
        next_block: NO_NEXT_BLOCK,
        entry_count: 0,
    }
}
fn empty_data(claim: ControlExtentClaim) -> Result<DataChunkHeader> {
    Ok(DataChunkHeader {
        magic: DATA_CHUNK_MAGIC,
        stream_id: claim.stream,
        chunk_seq: claim.sequence,
        next_chunk: NO_NEXT_BLOCK,
        chunk_blocks: claim.blocks,
        tail_block_delta: 0,
        tail_in_block: u32::try_from(size_of::<DataChunkHeader>())?,
    })
}

/// No metadata, header or RAM mutation before every span/predecessor validates.
/// Old bytes may be arbitrary only while ALL span identities remain original:
/// before the first Active write the protocol has fenced the new empty header.
pub(super) fn extent_inputs(
    view: &BlockRegionBackendView<'_>,
    plan: &ControlRegionPlan,
    claim: ControlExtentClaim,
    streams: &BTreeMap<u32, StreamState>,
    entries: &[BlockEntry],
) -> Result<RetryExtentInputs> {
    let end = claim
        .start
        .checked_add(claim.blocks)
        .context("retry extent overflow")?;
    ensure!(
        claim.blocks > 0
            && claim.start as usize >= reserved_metadata_blocks(view.num_blocks())?
            && end as usize <= view.num_blocks()
            && entries.len() == view.num_blocks(),
        "retry extent outside payload"
    );
    let new = BlockMeta::active(
        claim.kind,
        claim.generation,
        claim.stream,
        claim.start,
        claim.blocks,
    );
    let mut any_new = false;
    let mut all_new = true;
    for block in claim.start..end {
        let old = plan
            .original_metas
            .get(block as usize)
            .context("retry span outside original image")?;
        let actual = view.block_meta(block)?;
        ensure!(
            actual == *old || actual == new,
            "retry span generation/owner/extent changed"
        );
        ensure!(
            plan.original_used[block as usize] == 0,
            "retry extent was not originally free"
        );
        any_new |= actual == new;
        all_new &= actual == new;
    }
    if any_new {
        if claim.kind == BlockKind::Log {
            ensure!(
                view.log_block_header(claim.start)? == empty_log(claim),
                "retry would reset a nonempty or changed log header"
            );
        } else {
            ensure!(
                view.data_chunk_header(claim.start)? == empty_data(claim)?,
                "retry would reset a nonempty or changed data header"
            );
        }
    }
    let state = before_claim(plan, claim)?;
    let mut after = state;
    if claim.kind == BlockKind::Log {
        ensure!(
            state.next_log_block_seq == claim.sequence,
            "retry original log frontier differs from claim"
        );
        after.next_log_block_seq = claim
            .sequence
            .checked_add(1)
            .context("retry sequence overflow")?;
        after.current_log_block_start = Some(claim.start);
    } else {
        ensure!(
            state.next_data_chunk_seq == claim.sequence,
            "retry original data frontier differs from claim"
        );
        after.next_data_chunk_seq = claim
            .sequence
            .checked_add(1)
            .context("retry sequence overflow")?;
        after.current_data_chunk_start = Some(claim.start);
    }
    let current = streams.get(&claim.stream).copied().unwrap_or_default();
    ensure!(
        current == state || current == after,
        "retry cached stream frontier is neither before nor exact after"
    );
    let mut previous_log = None;
    let mut previous_data = None;
    if claim.kind == BlockKind::Log {
        if let Some(block) = state.current_log_block_start {
            ensure!(
                view.block_meta(block)? == expected_meta(plan, block)?,
                "retry log predecessor allocation changed"
            );
            let mut actual = view.log_block_header(block)?;
            let expected = match plan.original_headers.get(&block) {
                Some(ControlHeaderSnapshot::Log(h)) => *h,
                _ => empty_log(
                    *plan
                        .claims
                        .iter()
                        .find(|c| c.start == block)
                        .context("retry predecessor log unplanned")?,
                ),
            };
            ensure!(
                actual.next_block == NO_NEXT_BLOCK || (all_new && actual.next_block == claim.start),
                "retry predecessor log linked elsewhere or before full activation"
            );
            actual.next_block = NO_NEXT_BLOCK;
            ensure!(actual == expected, "retry predecessor log contents changed");
            previous_log = Some((block, actual));
        }
    } else if let Some(block) = state.current_data_chunk_start {
        ensure!(
            view.block_meta(block)? == expected_meta(plan, block)?,
            "retry data predecessor allocation changed"
        );
        let mut actual = view.data_chunk_header(block)?;
        let expected = match plan.original_headers.get(&block) {
            Some(ControlHeaderSnapshot::Data(h)) => *h,
            _ => empty_data(
                *plan
                    .claims
                    .iter()
                    .find(|c| c.start == block)
                    .context("retry predecessor data unplanned")?,
            )?,
        };
        ensure!(
            actual.next_chunk == NO_NEXT_BLOCK || (all_new && actual.next_chunk == claim.start),
            "retry predecessor data linked elsewhere or before full activation"
        );
        actual.next_chunk = NO_NEXT_BLOCK;
        ensure!(
            actual == expected,
            "retry predecessor data contents changed"
        );
        previous_data = Some((block, actual));
    }
    Ok(RetryExtentInputs {
        state_before: state,
        previous_log,
        previous_data,
    })
}

fn planned_next(plan: &ControlRegionPlan, claim: ControlExtentClaim) -> u32 {
    plan.claims
        .iter()
        .find(|other| {
            other.kind == claim.kind
                && other.stream == claim.stream
                && claim.sequence.checked_add(1) == Some(other.sequence)
        })
        .map_or(NO_NEXT_BLOCK, |c| c.start)
}

/// Targeted metadata and record checks only. Earlier acknowledged records remain
/// immutable under the same exclusion; complete semantic closure is checked by
/// final verification, rather than draining that closure in every retry step.
pub(super) fn record_headers(
    view: &BlockRegionBackendView<'_>,
    plan: &ControlRegionPlan,
    at: ControlRecordPlacement,
    record: &ControlPlannedRecord,
) -> Result<(DataChunkHeader, LogBlockHeader)> {
    let data = plan.claims[at.data_claim];
    let log = plan.claims[at.log_claim];
    ensure!(
        data.stream == record.data_stream() && log.stream == record.stream(),
        "retry record streams changed"
    );
    for claim in [data, log] {
        let expected = BlockMeta::active(
            claim.kind,
            claim.generation,
            claim.stream,
            claim.start,
            claim.blocks,
        );
        for block in claim.start
            ..claim
                .start
                .checked_add(claim.blocks)
                .context("retry record span overflow")?
        {
            ensure!(
                view.block_meta(block)? == expected,
                "retry record allocation changed"
            );
        }
    }
    let dh = view.data_chunk_header(data.start)?;
    let lh = view.log_block_header(log.start)?;
    let end = at
        .data_offset
        .checked_add(record.encoded_data().len())
        .context("retry record offset overflow")?;
    ensure!(
        end <= (data.blocks as usize)
            .checked_mul(BLOCK_SIZE)
            .context("retry record capacity overflow")?,
        "retry record exceeds claim"
    );
    let tail = (dh.tail_block_delta as usize)
        .checked_mul(BLOCK_SIZE)
        .and_then(|x| x.checked_add(dh.tail_in_block as usize))
        .context("retry tail overflow")?;
    let after_count = at
        .log_entry
        .checked_add(1)
        .context("retry record count overflow")?;
    ensure!(
        dh.magic == DATA_CHUNK_MAGIC
            && dh.stream_id == data.stream
            && dh.chunk_seq == data.sequence
            && dh.chunk_blocks == data.blocks
            && dh.next_chunk == planned_next(plan, data)
            && (tail == at.data_offset || tail == end),
        "retry data header is not exact before/after"
    );
    ensure!(
        lh.magic == LOG_BLOCK_MAGIC
            && lh.stream_id == log.stream
            && lh.block_seq == log.sequence
            && lh.next_block == planned_next(plan, log)
            && (lh.entry_count == at.log_entry || lh.entry_count == after_count),
        "retry log header is not exact before/after"
    );
    if tail == end {
        let offset = (data.start as usize)
            .checked_mul(BLOCK_SIZE)
            .and_then(|x| x.checked_add(at.data_offset))
            .context("retry body address overflow")?;
        view.with_mapped_slice(offset, record.encoded_data().len(), &mut |bytes| {
            ensure!(
                bytes == record.encoded_data(),
                "retry advanced data tail has a different body"
            );
            Ok(())
        })?;
    }
    if lh.entry_count == after_count {
        ensure!(tail == end, "counted retry record has unpublished data");
        let lp = record.lp_metadata();
        let mut expected = TxLogEntry::new(
            lp.logical_id(),
            lp.version(),
            lp.tx_meta(),
            data.start
                .checked_add(u32::try_from(at.data_offset / BLOCK_SIZE)?)
                .context("retry LP address overflow")?,
            u32::try_from(at.data_offset % BLOCK_SIZE)?,
        );
        expected.set_role(lp.role());
        expected.set_data_block_generation(data.generation)?;
        expected.seal_crc32();
        ensure!(
            view.log_block_entry(log.start, at.log_entry)? == expected,
            "counted retry LP differs from immutable planned record"
        );
    }
    Ok((dh, lh))
}

impl ControlReservation<'_> {
    /// Requires a retained failed step. Called by explicit backend dispatch;
    /// successful replay advances exactly once, every error keeps failed=true.
    pub(crate) fn retry_current_step(
        &mut self,
        writer: ControlRegionWriter<'_>,
    ) -> Result<ControlRetryOutcome> {
        ensure!(self.failed, "control retry requires a retained failed step");
        self.seal_stabilized = false;
        self.note_pending_cursor(true);
        if let Some((scope, claim)) = self.next_extent() {
            ensure!(
                self.next_record == 0,
                "extent retry after record publication"
            );
            let access = self.barrier.access(scope.region)?;
            let plan = &self.cohort.regions[&scope.region];
            match writer {
                ControlRegionWriter::File(n) => n.initialize_control_extent_with_mode(
                    &access,
                    plan,
                    claim,
                    ReservedWriteMode::Retry,
                )?,
                ControlRegionWriter::Dax(n) => n.initialize_control_extent_with_mode(
                    &access,
                    plan,
                    claim,
                    ReservedWriteMode::Retry,
                )?,
            }
            self.next_extent += 1;
            self.failed = false;
            self.note_pending_cursor(false);
            return Ok(ControlRetryOutcome::ExtentInitialized);
        }
        let record = self
            .cohort
            .publication
            .records()
            .get(self.next_record)
            .context("failed control step has no pending record")?;
        let scope = record.scope();
        let plan = &self.cohort.regions[&scope.region];
        let at = plan.records[self.next_record];
        let access = self.barrier.access(scope.region)?;
        let receipt = match writer {
            ControlRegionWriter::File(n) => n.append_control_record_with_mode(
                &access,
                plan,
                at,
                record,
                ReservedWriteMode::Retry,
            )?,
            ControlRegionWriter::Dax(n) => n.append_control_record_with_mode(
                &access,
                plan,
                at,
                record,
                ReservedWriteMode::Retry,
            )?,
        };
        self.last_receipt = Some(receipt);
        self.next_record += 1;
        self.seal_stabilized = false;
        self.failed = false;
        self.note_pending_cursor(false);
        Ok(ControlRetryOutcome::RecordPublished(receipt))
    }
}

#[cfg(test)]
mod tests;
