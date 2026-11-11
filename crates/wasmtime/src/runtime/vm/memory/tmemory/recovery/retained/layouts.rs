//! Fresh regional schema inputs without constructing recovered object graphs.
//! The parent pins the source and checks its stamp before every step/handoff.
use super::super::control_activation::ControlRegionRecoveryInput;
use super::*;
use crate::runtime::transaction::type_layout::PersistentTypeLayout;
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};
use crate::runtime::vm::block_region::{
    BLOCK_SIZE, MetaDataDesc, validate_type_layout_metadata_desc,
};
use crate::runtime::vm::memory::tmemory::durable_log::{REGION_MAGIC, RegionHeader};
use crate::runtime::vm::memory::tmemory::metadata::{
    BLOCK_TABLE_START_BLOCK, METADATA_DESC_BLOCK_COUNT, TYPE_LAYOUT_METADATA_HEADER_LEN,
    block_table_block_count, metadata_desc_start_block, type_layout_payload_len,
};

#[derive(Clone, Copy, Debug)]
enum Phase {
    Header,
    Descriptor,
    Length,
    Payload,
    Decode,
    Done,
}

#[derive(Debug)]
struct RegionLayouts {
    phase: Phase,
    offset: usize,
    len: usize,
    fixed: [u8; 48],
    filled: usize,
    payload: Vec<u8>,
    decoded: usize,
    layouts: TypeLayoutRegistry,
}
impl Default for RegionLayouts {
    fn default() -> Self {
        Self {
            phase: Phase::Header,
            offset: 0,
            len: size_of::<RegionHeader>(),
            fixed: [0; 48],
            filled: 0,
            payload: Vec::new(),
            decoded: 0,
            layouts: TypeLayoutRegistry::default(),
        }
    }
}
impl RegionLayouts {
    fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let mut p = SourcePreparation::default();
        if matches!(self.phase, Phase::Done) {
            p.done = true;
            return Ok(p);
        }
        if budget.work == 0 {
            return Ok(p);
        }
        if matches!(self.phase, Phase::Decode) {
            if self.decoded == self.payload.len() {
                self.phase = Phase::Done;
                p.done = true;
            } else {
                // Existing schema caps bound a single record to 64 KiB and
                // 4096 fields. Decode/insert the same codec as full recovery.
                let (layout, consumed) =
                    PersistentTypeLayout::decode_prefix(&self.payload[self.decoded..])?;
                self.layouts.insert(layout)?;
                self.decoded += consumed;
            }
            p.work = 1;
            return Ok(p);
        }
        let count =
            (self.len - self.filled).min(usize::try_from(budget.bytes).unwrap_or(usize::MAX));
        if count == 0 {
            return Ok(p);
        }
        let at = self
            .offset
            .checked_add(self.filled)
            .context("layout preparation offset overflow")?;
        let bytes = view.read(at, count)?;
        ensure!(bytes.len() == count, "layout preparation short read");
        if matches!(self.phase, Phase::Payload) {
            self.payload.extend_from_slice(&bytes);
        } else {
            self.fixed[self.filled..self.filled + count].copy_from_slice(&bytes);
        }
        self.filled += count;
        p.bytes = count as u64;
        p.work = 1;
        if self.filled != self.len {
            return Ok(p);
        }
        match self.phase {
            Phase::Header => {
                let header = RegionHeader::from_bytes(&self.fixed[..self.len])?;
                ensure!(
                    header.magic == REGION_MAGIC && header.storage_incarnation.is_valid(),
                    "layout preparation requires valid region identity"
                );
                ensure!(
                    header.block_size as usize == BLOCK_SIZE
                        && header.block_size as usize == view.block_size()
                        && header.num_blocks as usize == view.num_blocks()
                        && header.block_table_start_block == BLOCK_TABLE_START_BLOCK
                        && header.block_table_block_count
                            == block_table_block_count(view.num_blocks())?
                        && header.metadata_descs_start_block
                            == metadata_desc_start_block(view.num_blocks())?
                        && header.metadata_descs_block_count == METADATA_DESC_BLOCK_COUNT
                        && header.num_descs == 1,
                    "layout preparation has malformed metadata descriptor table header"
                );
                self.offset = (header.metadata_descs_start_block as usize)
                    .checked_mul(view.block_size())
                    .context("layout descriptor offset overflow")?;
                self.len = size_of::<MetaDataDesc>();
                self.phase = Phase::Descriptor;
            }
            Phase::Descriptor => {
                let desc = MetaDataDesc::from_bytes(&self.fixed[..self.len])?;
                validate_type_layout_metadata_desc(desc, view.num_blocks())?;
                self.offset =
                    usize::try_from(desc.offset).context("layout metadata offset overflow")?;
                self.len = TYPE_LAYOUT_METADATA_HEADER_LEN;
                self.phase = Phase::Length;
            }
            Phase::Length => {
                self.len = type_layout_payload_len(&self.fixed[..self.len], view.block_size())?;
                self.offset = self
                    .offset
                    .checked_add(TYPE_LAYOUT_METADATA_HEADER_LEN)
                    .context("layout payload offset overflow")?;
                self.phase = if self.len == 0 {
                    Phase::Decode
                } else {
                    Phase::Payload
                };
            }
            Phase::Payload => {
                self.phase = Phase::Decode;
            }
            Phase::Decode | Phase::Done => unreachable!(),
        }
        self.filled = 0;
        Ok(p)
    }
}

#[derive(Debug)]
pub(crate) struct RetainedLayoutInputsCursor {
    reader: GcPageReader,
    region: u32,
    regions: u32,
    current: RegionLayouts,
    inputs: Vec<ControlRegionRecoveryInput>,
    poisoned: bool,
}
impl RetainedLayoutInputsCursor {
    /// Constructor reads no storage or layout records.
    pub(crate) fn new(reader: GcPageReader) -> Result<Self> {
        let regions = reader.region_count()?;
        Ok(Self {
            reader,
            region: 0,
            regions,
            current: RegionLayouts::default(),
            inputs: Vec::new(),
            poisoned: false,
        })
    }
    pub(crate) fn step(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        ensure!(
            !self.poisoned,
            "layout preparation requires restart after error"
        );
        if self.region == self.regions {
            return Ok(SourcePreparation {
                done: true,
                ..Default::default()
            });
        }
        let result = self
            .reader
            .with_region_view(self.region, |view| self.current.step(view, budget));
        let mut p = match result {
            Ok(p) => p,
            Err(e) => {
                self.poisoned = true;
                return Err(e);
            }
        };
        if p.done {
            let complete = core::mem::take(&mut self.current);
            self.inputs.push(ControlRegionRecoveryInput {
                type_layouts: complete.layouts,
                options: RecoveryOptions::default(),
            });
            self.region += 1;
        }
        p.done = self.region == self.regions;
        Ok(p)
    }
    pub(crate) fn finish(self) -> Result<Vec<ControlRegionRecoveryInput>> {
        ensure!(
            !self.poisoned && self.region == self.regions,
            "layout preparation incomplete"
        );
        Ok(self.inputs)
    }
}

#[cfg(test)]
mod tests;
