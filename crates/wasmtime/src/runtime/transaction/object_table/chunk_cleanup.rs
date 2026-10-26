//! Mapping-aware resident cleanup. This is not physical retirement authority.
use super::*;
use crate::runtime::transaction::persist::{GcObjectChunkRef, GcObjectRecordRef};
use crate::runtime::vm::block_region::{BlockRegionBackendView, GcBlockKind, MappedGcReadBackend};

#[derive(Clone, Debug)]
pub(crate) struct MappedChunkScope {
    chunk: GcObjectChunkRef,
    source: Arc<dyn MappedRegionSource>,
    backend: Option<MappedGcReadBackend>,
}

impl MappedChunkScope {
    pub(crate) fn source_key(&self) -> super::super::region_runtime::SourceKey {
        super::super::region_runtime::SourceKey {
            incarnation_high: self.chunk.incarnation_high,
            incarnation_low: self.chunk.incarnation_low,
            region: self.chunk.region,
            chunk: self.chunk.chunk,
            span_blocks: self.chunk.blocks,
            generation: self.chunk.generation,
        }
    }
    pub(crate) fn new(view: &BlockRegionBackendView<'_>, chunk: GcObjectChunkRef) -> Result<Self> {
        let scope = Self {
            chunk,
            source: view
                .mapped_region_source()
                .context("chunk cleanup requires mapped storage")?,
            backend: Some(MappedGcReadBackend::from_view(view)?),
        };
        scope.validate_current()?;
        Ok(scope)
    }

    /// Admission keeps the mapping stable. Recheck the current head on every
    /// cleanup step; full span validation remains the retirement obligation.
    pub(crate) fn validate_current(&self) -> Result<()> {
        let end = self
            .chunk
            .chunk
            .checked_add(self.chunk.blocks)
            .context("cleanup chunk range overflow")?;
        ensure!(self.chunk.blocks > 0, "cleanup chunk must be nonempty");
        if let Some(backend) = &self.backend {
            let view = BlockRegionBackendView::new(backend);
            let incarnation = view.storage_incarnation()?;
            ensure!(
                incarnation.high == self.chunk.incarnation_high
                    && incarnation.low == self.chunk.incarnation_low,
                "cleanup chunk incarnation mismatch"
            );
            ensure!(
                end as usize <= view.num_blocks(),
                "cleanup chunk exceeds mapped region"
            );
            let meta = view.block_meta(self.chunk.chunk)?;
            ensure!(
                meta.is_active_or_sealed()?
                    && meta.kind()? == GcBlockKind::ObjectData
                    && meta.chunk_start == self.chunk.chunk
                    && meta.chunk_blocks == self.chunk.blocks
                    && meta.generation == self.chunk.generation,
                "cleanup chunk generation or identity mismatch"
            );
        }
        Ok(())
    }

    fn base_address(&self) -> Result<usize> {
        let at = (self.chunk.chunk as usize)
            .checked_mul(BLOCK_SIZE)
            .context("cleanup base overflow")?;
        mapped_address(&*self.source, at)
    }

    pub(crate) fn contains_source(&self, source: &PersistentObjectRecordSource) -> Result<bool> {
        // Slice identity distinguishes cloned files with equal UUIDs and equal
        // local offsets. Arc wrapper identity does not: fresh wrappers around
        // the same mapping must match. No bytes are dereferenced after callback.
        let base = self.base_address()?;
        let record = mapped_address(
            &*source.mapped_source,
            usize::try_from(source.location.data_record_offset)?,
        )?;
        let Some(delta) = record.checked_sub(base) else {
            return Ok(false);
        };
        let capacity = (self.chunk.blocks as usize)
            .checked_mul(BLOCK_SIZE)
            .context("cleanup capacity overflow")?;
        let len = usize::try_from(source.location.record_len)?
            .checked_add(24)
            .context("cleanup record length overflow")?;
        Ok(delta.checked_add(len).is_some_and(|end| end <= capacity))
    }

    pub(crate) fn names_record(
        &self,
        source: &PersistentObjectRecordSource,
        reference: GcObjectRecordRef,
    ) -> Result<bool> {
        if reference.region != self.chunk.region
            || reference.incarnation_high != self.chunk.incarnation_high
            || reference.incarnation_low != self.chunk.incarnation_low
            || reference.chunk != self.chunk.chunk
            || reference.generation != self.chunk.generation
            || reference.block < self.chunk.chunk
            || reference.offset as usize >= BLOCK_SIZE
            || source.location.record_len.checked_add(24) != Some(u64::from(reference.len))
        {
            return Ok(false);
        }
        self.validate_current()?;
        if !self.contains_source(source)? {
            // A separate mapping can alias the same physical file. Without a
            // backing namespace certificate, equal local addresses cannot be
            // treated as proof of supersession by the retirement caller.
            ensure!(
                source.location.data_block != reference.block
                    || source.location.data_offset != reference.offset,
                "cleaner cannot resolve equal local addresses in distinct mappings"
            );
            return Ok(false);
        }
        let delta = ((reference.block - self.chunk.chunk) as usize)
            .checked_mul(BLOCK_SIZE)
            .and_then(|n| n.checked_add(reference.offset as usize))
            .context("cleanup record address overflow")?;
        let expected = self
            .base_address()?
            .checked_add(delta)
            .context("cleanup mapped address overflow")?;
        Ok(mapped_address(
            &*source.mapped_source,
            usize::try_from(source.location.data_record_offset)?,
        )? == expected)
    }

    #[cfg(test)]
    pub(crate) fn synthetic(source: Arc<dyn MappedRegionSource>, start: u32, blocks: u32) -> Self {
        Self {
            source,
            backend: None,
            chunk: GcObjectChunkRef {
                incarnation_high: 1,
                incarnation_low: 1,
                region: 0,
                chunk: start,
                generation: 0,
                blocks,
            },
        }
    }
}

fn mapped_address(source: &dyn MappedRegionSource, at: usize) -> Result<usize> {
    let mut address = None;
    source.with_mapped_slice(at, 1, &mut |bytes| {
        ensure!(
            address.is_none() && bytes.len() == 1,
            "invalid mapping callback for cleanup"
        );
        address = Some(bytes.as_ptr().addr());
        Ok(())
    })?;
    address.context("mapping callback omitted cleanup address")
}
