//! Fixed metadata reads shared by synchronous and cooperative attempt scans.
use super::super::super::super::durable_log::{REGION_MAGIC, RegionHeader};
use super::*;
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};

#[derive(Debug, Default)]
pub(super) struct AttemptRead {
    phase: u8,
    scratch: Vec<u8>,
    region: Option<RegionHeader>,
    meta: Option<BlockMeta>,
    header: Option<LogBlockHeader>,
}
impl AttemptRead {
    fn part(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        at: usize,
        len: usize,
        budget: u64,
    ) -> Result<(u64, Option<Vec<u8>>)> {
        let n = (len - self.scratch.len()).min(usize::try_from(budget).unwrap_or(usize::MAX));
        ensure!(n != 0, "attempt metadata needs bytes");
        let bytes = view.read(
            at.checked_add(self.scratch.len())
                .context("attempt read overflow")?,
            n,
        )?;
        ensure!(bytes.len() == n, "truncated attempt metadata");
        self.scratch.extend_from_slice(&bytes);
        Ok((
            n as u64,
            (self.scratch.len() == len).then(|| core::mem::take(&mut self.scratch)),
        ))
    }
}
impl ControlAttemptCursor {
    pub(crate) fn step_ranged(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        inventory: &PhysicalInventory,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        ensure!(!self.poisoned, "control attempt scan requires restart");
        let result = self.advance_ranged(view, inventory, budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn advance_ranged(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        inventory: &PhysicalInventory,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        ensure!(
            self.scope.is_none_or(|old| old == inventory.scope),
            "control attempt storage scope changed"
        );
        let mut p = SourcePreparation::default();
        while !self.done && p.work < budget.work {
            if self.staged.phase == 0 {
                if p.bytes == budget.bytes {
                    break;
                }
                let (n, bytes) =
                    self.staged
                        .part(view, 0, size_of::<RegionHeader>(), budget.bytes - p.bytes)?;
                p.bytes += n;
                if let Some(bytes) = bytes {
                    let h = RegionHeader::from_bytes(bytes)?;
                    ensure!(
                        h.magic == REGION_MAGIC
                            && h.block_size as usize == view.block_size()
                            && h.num_blocks as usize == view.num_blocks()
                            && h.storage_incarnation.high == inventory.scope.incarnation_high
                            && h.storage_incarnation.low == inventory.scope.incarnation_low
                            && self.scope.is_none_or(|old| old == inventory.scope),
                        "control attempt storage scope changed"
                    );
                    self.scope = Some(inventory.scope);
                    self.staged.region = Some(h);
                    self.staged.phase = 1;
                }
            } else if self.stream == 2 {
                self.done = true;
            } else {
                let stream = [GC_CONTROL_STREAM, GC_CARRIER_STREAM][self.stream];
                let address = inventory
                    .streams
                    .get(&stream)
                    .and_then(|s| s.logs.get(self.block))
                    .copied();
                if let Some(address) = address {
                    if self.staged.phase == 1 {
                        if p.bytes == budget.bytes {
                            break;
                        }
                        let at = (self.staged.region.unwrap().block_table_start_block as usize)
                            .checked_mul(view.block_size())
                            .and_then(|at| {
                                (address.block as usize)
                                    .checked_mul(BlockMeta::BYTE_LEN)
                                    .and_then(|n| at.checked_add(n))
                            })
                            .context("attempt metadata address overflow")?;
                        let (n, bytes) = self.staged.part(
                            view,
                            at,
                            BlockMeta::BYTE_LEN,
                            budget.bytes - p.bytes,
                        )?;
                        p.bytes += n;
                        if let Some(bytes) = bytes {
                            self.staged.meta = Some(BlockMeta::from_bytes(bytes)?);
                            self.staged.phase = 2;
                        }
                    } else if self.staged.phase == 2 {
                        if p.bytes == budget.bytes {
                            break;
                        }
                        let at = (address.block as usize)
                            .checked_mul(view.block_size())
                            .context("attempt log address overflow")?;
                        let (n, bytes) = self.staged.part(
                            view,
                            at,
                            size_of::<LogBlockHeader>(),
                            budget.bytes - p.bytes,
                        )?;
                        p.bytes += n;
                        if let Some(bytes) = bytes {
                            let h = LogBlockHeader::from_bytes(bytes)?;
                            self.validate_block(
                                view.block_size(),
                                address,
                                self.staged.meta.unwrap(),
                                h,
                                stream,
                            )?;
                            self.staged.header = Some(h);
                            self.staged.phase = 3;
                        }
                    } else if self.entry == self.staged.header.unwrap().entry_count {
                        self.previous_sequence = Some(address.sequence);
                        self.block += 1;
                        self.entry = 0;
                        self.header = None;
                        self.staged.phase = 1;
                    } else {
                        if p.bytes == budget.bytes {
                            break;
                        }
                        let at = (address.block as usize)
                            .checked_mul(view.block_size())
                            .and_then(|at| at.checked_add(size_of::<LogBlockHeader>()))
                            .and_then(|at| {
                                (self.entry as usize)
                                    .checked_mul(size_of::<TxLogEntry>())
                                    .and_then(|n| at.checked_add(n))
                            })
                            .context("attempt entry address overflow")?;
                        let (n, bytes) = self.staged.part(
                            view,
                            at,
                            size_of::<TxLogEntry>(),
                            budget.bytes - p.bytes,
                        )?;
                        p.bytes += n;
                        if let Some(bytes) = bytes {
                            let e = TxLogEntry::from_bytes(bytes)?;
                            self.admit_entry(address, self.staged.header.unwrap(), e, stream)?;
                            self.entry += 1;
                        }
                    }
                } else {
                    self.advance_stream();
                    self.staged.phase = 1;
                }
            }
            p.work += 1;
        }
        p.done = self.done;
        Ok(p)
    }
    pub(super) fn validate_block(
        &mut self,
        block_size: usize,
        a: super::super::super::committed_scan::IndexedLogBlock,
        m: BlockMeta,
        h: LogBlockHeader,
        stream: u32,
    ) -> Result<()> {
        let capacity = block_size
            .checked_sub(size_of::<LogBlockHeader>())
            .context("control attempt block too short")?
            / size_of::<TxLogEntry>();
        ensure!(
            m.is_active_or_sealed()?
                && m.kind()? == BlockKind::Log
                && m.generation == a.generation
                && m.chunk_start == a.block
                && m.chunk_blocks == 1
                && m.owner_thread == stream
                && h.magic == LOG_BLOCK_MAGIC
                && h.stream_id == stream
                && h.block_seq == a.sequence
                && h.entry_count as usize <= capacity,
            "control attempt log identity changed"
        );
        let identity = (a.block, a.generation, a.sequence, h.entry_count);
        if let Some(old) = self.header {
            ensure!(
                old == identity,
                "control attempt log count/identity changed"
            );
        } else {
            ensure!(
                self.previous_sequence.is_none_or(|old| old < a.sequence),
                "duplicate or conflicting control log block sequence"
            );
            self.header = Some(identity);
        }
        Ok(())
    }
    pub(super) fn admit_entry(
        &mut self,
        a: super::super::super::committed_scan::IndexedLogBlock,
        h: LogBlockHeader,
        entry: TxLogEntry,
        stream: u32,
    ) -> Result<()> {
        #[cfg(test)]
        crate::runtime::transaction::recovery_measurement::native(|n, valid| {
            crate::runtime::transaction::recovery_measurement::increment(
                &mut n.control_attempt_entry_visits,
                valid,
            )
        });
        ensure!(
            entry.validate_crc32(),
            "corrupt control seal/carrier log entry"
        );
        ensure!(
            entry.role()? == TxLogEntryRole::Gc
                && entry.version == entry.tx_meta >> 1
                && entry.logical_id != 0,
            "invalid control attempt log identity"
        );
        let scope = self.scope.unwrap();
        let located = AttemptEntry {
            position: ReplayPosition {
                incarnation: StorageIncarnation {
                    high: scope.incarnation_high,
                    low: scope.incarnation_low,
                },
                stream,
                block: a.block,
                generation: a.generation,
                sequence: a.sequence,
                entry: self.entry,
            },
            entry,
            entry_count: h.entry_count,
        };
        if stream == GC_CONTROL_STREAM {
            self.observed.max_control_serial = Some(
                self.observed
                    .max_control_serial
                    .map_or(entry.logical_id, |v| v.max(entry.logical_id)),
            );
            self.observed.max_control_txid = Some(
                self.observed
                    .max_control_txid
                    .map_or(entry.version, |v| v.max(entry.version)),
            );
            if !self.allocation_only {
                self.control.push(located);
            }
        } else {
            self.observed.max_carrier_nonce = Some(
                self.observed
                    .max_carrier_nonce
                    .map_or(entry.logical_id, |v| v.max(entry.logical_id)),
            );
            self.observed.max_carrier_txid = Some(
                self.observed
                    .max_carrier_txid
                    .map_or(entry.version, |v| v.max(entry.version)),
            );
            if !self.allocation_only {
                self.carriers.push(located);
            }
        }
        Ok(())
    }
}
