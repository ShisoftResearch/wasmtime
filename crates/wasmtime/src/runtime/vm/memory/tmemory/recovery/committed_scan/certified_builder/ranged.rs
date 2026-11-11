//! Same builder checks with each fixed metadata observation staged in bytes.
use super::super::ranged::FixedRead;
use super::*;

#[derive(Clone, Copy, Debug)]
enum Phase {
    Scope,
    Meta {
        region: RegionHeader,
        address: IndexedLogBlock,
    },
    Header {
        address: IndexedLogBlock,
        meta: BlockMeta,
    },
}

#[derive(Debug)]
pub(super) struct BuilderRead {
    phase: Phase,
    fixed: FixedRead,
}

impl Default for BuilderRead {
    fn default() -> Self {
        Self {
            phase: Phase::Scope,
            fixed: FixedRead::default(),
        }
    }
}

impl CertifiedReplayCursorBuilder {
    /// At most `budget.bytes` physical metadata bytes and `budget.work` read
    /// slices. Uses only resident index descriptors. Scope validation, exact
    /// tail checks and cursor construction are identical to the work-only path.
    pub(crate) fn step_ranged(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        budget: ReadBudget,
    ) -> Result<RangedScanProgress> {
        let result = self.step_ranged_inner(view, index, budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn step_ranged_inner(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        budget: ReadBudget,
    ) -> Result<RangedScanProgress> {
        ensure!(
            !self.poisoned,
            "certified replay builder invalidated by prior error"
        );
        ensure!(
            budget.work > 0 && budget.bytes > 0,
            "ranged builder budget must be positive"
        );
        if self.done {
            return Ok(RangedScanProgress {
                bytes: 0,
                operations: 0,
                status: ScanStatus::Exhausted,
            });
        }
        let mut staged = self.staged.take().unwrap_or_default();
        let mut bytes = budget.bytes;
        let mut operations = 0;
        let work = usize::try_from(budget.work).unwrap_or(usize::MAX);
        while operations < work && bytes > 0 && !self.done {
            operations += 1;
            let complete = match staged.phase {
                Phase::Scope => {
                    if !staged
                        .fixed
                        .advance(view, 0, size_of::<RegionHeader>(), &mut bytes)?
                    {
                        continue;
                    }
                    let region =
                        RegionHeader::from_bytes(&staged.fixed.bytes[..size_of::<RegionHeader>()])?;
                    ensure!(
                        region.magic == REGION_MAGIC && region.storage_incarnation.is_valid(),
                        "GC discovery requires a valid persistent region incarnation"
                    );
                    ensure!(
                        region.block_size as usize == view.block_size()
                            && region.num_blocks as usize == view.num_blocks(),
                        "GC reader region header changed"
                    );
                    let incarnation = region.storage_incarnation;
                    match &self.start {
                        Start::Closed(start) => start.validate_scope_parts(
                            incarnation,
                            view.block_size(),
                            self.region,
                        )?,
                        Start::Prefix(start) => start.validate_scope_parts(
                            incarnation,
                            view.block_size(),
                            self.region,
                        )?,
                    }
                    ensure!(
                        self.incarnation.is_none_or(|old| old == incarnation),
                        "certified replay builder storage changed"
                    );
                    self.incarnation = Some(incarnation);
                    if let Some(address) = index.resident_block_at(self.ordinal)? {
                        ensure!(
                            (address.block as usize) < view.num_blocks(),
                            "GC reader block outside region"
                        );
                        staged.phase = Phase::Meta { region, address };
                    } else {
                        self.validate_finish()?;
                        self.done = true;
                    }
                    false
                }
                Phase::Meta { region, address } => {
                    let offset = (region.block_table_start_block as usize)
                        .checked_mul(view.block_size())
                        .and_then(|base| {
                            (address.block as usize)
                                .checked_mul(BlockMeta::BYTE_LEN)
                                .and_then(|delta| base.checked_add(delta))
                        })
                        .context("staged replay block metadata offset overflow")?;
                    if !staged
                        .fixed
                        .advance(view, offset, BlockMeta::BYTE_LEN, &mut bytes)?
                    {
                        continue;
                    }
                    let meta = BlockMeta::from_bytes(&staged.fixed.bytes[..BlockMeta::BYTE_LEN])?;
                    staged.phase = Phase::Header { address, meta };
                    false
                }
                Phase::Header { address, meta } => {
                    let offset = (address.block as usize)
                        .checked_mul(view.block_size())
                        .context("staged replay log offset overflow")?;
                    if !staged.fixed.advance(
                        view,
                        offset,
                        size_of::<LogBlockHeader>(),
                        &mut bytes,
                    )? {
                        continue;
                    }
                    let header = LogBlockHeader::from_bytes(
                        &staged.fixed.bytes[..size_of::<LogBlockHeader>()],
                    )?;
                    validate_certified_block_parts(
                        view.block_size(),
                        address,
                        self.stream_floor().0,
                        meta,
                        header,
                    )?;
                    self.consume(address, header)?;
                    true
                }
            };
            staged.fixed = FixedRead::default();
            if complete {
                staged.phase = Phase::Scope;
            }
        }
        if !self.done {
            self.staged = Some(staged);
        }
        Ok(RangedScanProgress {
            bytes: budget.bytes - bytes,
            operations,
            status: if self.done {
                ScanStatus::Exhausted
            } else {
                ScanStatus::More
            },
        })
    }
}
