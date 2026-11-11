//! Append-time LP identity. This is a mutation receipt, never commit, recovery,
//! prefix-retirement, or flush proof. Only the actual append path constructs it.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RegionIdentity {
    Persistent(StorageIncarnation),
    Volatile(StorageIncarnation),
}
fn identity(view: &BlockRegionBackendView<'_>) -> Result<RegionIdentity> {
    match view.backend.volatile_replay_incarnation() {
        Some(id) => Ok(RegionIdentity::Volatile(id)),
        None => Ok(RegionIdentity::Persistent(view.storage_incarnation()?)),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NativeLogAppendReceipt {
    identity: RegionIdentity,
    stream: u32,
    block: u32,
    generation: u32,
    sequence: u32,
    entry: u32,
    preimage: TxLogEntry,
}
impl NativeLogAppendReceipt {
    /// Called immediately after append under that append's exclusive borrow and
    /// enclosing storage-operation guard, not by a later marker reconstruction.
    pub(super) fn capture(
        view: &BlockRegionBackendView<'_>,
        stream: u32,
        block: u32,
        expected: TxLogEntry,
    ) -> Result<Self> {
        let header = view.log_block_header(block)?;
        let meta = view.block_meta(block)?;
        let entry = header
            .entry_count
            .checked_sub(1)
            .context("append receipt requires an actual LP")?;
        let preimage = view.log_block_entry(block, entry)?;
        ensure!(
            expected.validate_crc32() && preimage == expected,
            "append receipt differs from actual appended LP"
        );
        ensure!(
            meta.is_active_or_sealed()?
                && meta.kind()? == BlockKind::Log
                && meta.chunk_start == block
                && meta.chunk_blocks == 1
                && meta.owner_thread == stream
                && header.magic == LOG_BLOCK_MAGIC
                && header.stream_id == stream,
            "append receipt log allocation identity mismatch"
        );
        preimage.role()?;
        Ok(Self {
            identity: identity(view)?,
            stream,
            block,
            generation: meta.generation,
            sequence: header.block_seq,
            entry,
            preimage,
        })
    }
    pub(crate) fn block(self) -> u32 {
        self.block
    }
    pub(crate) fn generation(self) -> u32 {
        self.generation
    }
    pub(crate) fn sequence(self) -> u32 {
        self.sequence
    }
    pub(crate) fn entry(self) -> u32 {
        self.entry
    }
    pub(crate) fn stream(self) -> u32 {
        self.stream
    }
    pub(crate) fn txid(self) -> u32 {
        self.preimage.tx_meta >> 1
    }
    pub(crate) fn preimage(self) -> TxLogEntry {
        self.preimage
    }
    pub(crate) fn validate_current(self, view: &BlockRegionBackendView<'_>) -> Result<()> {
        if view.mapped_region_source().is_some() {
            // Re-read span metadata from the actual mapping, not the writer's
            // cached allocator image between mark, flush and fence calls.
            let mapped = MappedGcReadBackend::from_view(view)?;
            return self.validate_current_inner(&BlockRegionBackendView::new(&mapped));
        }
        self.validate_current_inner(view)
    }
    fn validate_current_inner(self, view: &BlockRegionBackendView<'_>) -> Result<()> {
        let meta = view.block_meta(self.block)?;
        let header = view.log_block_header(self.block)?;
        ensure!(
            meta.is_active_or_sealed()?
                && meta.kind()? == BlockKind::Log
                && meta.owner_thread == self.stream
                && meta.chunk_start == self.block
                && meta.chunk_blocks == 1
                && header.magic == LOG_BLOCK_MAGIC
                && header.stream_id == self.stream
                && header.next_block == NO_NEXT_BLOCK,
            "append receipt log allocation is no longer the terminal tail"
        );
        self.validate_position(view, self.stream, self.block, header, self.entry)?;
        self.validate_preimage(view.log_block_entry(self.block, self.entry)?)
    }
    pub(super) fn validate_position(
        self,
        view: &BlockRegionBackendView<'_>,
        stream: u32,
        block: u32,
        header: LogBlockHeader,
        entry: u32,
    ) -> Result<()> {
        ensure!(
            identity(view)? == self.identity
                && stream == self.stream
                && block == self.block
                && view.block_meta(block)?.generation == self.generation
                && header.block_seq == self.sequence
                && entry == self.entry
                && self.entry.checked_add(1) == Some(header.entry_count),
            "transactional commit LP append receipt allocation or tail position mismatch"
        );
        Ok(())
    }
    pub(super) fn validate_preimage(self, actual: TxLogEntry) -> Result<()> {
        ensure!(
            actual.validate_crc32(),
            "corrupt transactional commit LP entry"
        );
        let mut actual = actual;
        let mut expected = self.preimage;
        actual.tx_meta &= !1;
        expected.tx_meta &= !1;
        ensure!(
            actual == expected,
            "transactional commit LP marker does not match its appended LP (including txid)"
        );
        Ok(())
    }
}
