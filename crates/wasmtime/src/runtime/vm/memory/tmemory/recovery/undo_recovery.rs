//! Join undo obligations before reading bodies. Committed version floors from
//! every stream/region suppress obsolete abandoned writes; no missing-body or
//! decoder error can stand in for an authenticated rollback discharge.
use super::*;
use crate::runtime::transaction::persist::GcPageReader;

#[derive(Debug, Default)]
pub(super) struct UndoMetadata {
    pending: Vec<(u32, TxLogEntry)>,
    committed: BTreeMap<u64, u32>,
    committed_entries: Vec<(u32, TxLogEntry)>,
}
impl UndoMetadata {
    pub(super) fn note_committed(&mut self, region: u32, entry: TxLogEntry) {
        self.committed_entries.push((region, entry));
        self.note_floor(entry.logical_id, entry.version);
    }
    fn note_floor(&mut self, logical: u64, version: u32) {
        self.committed
            .entry(logical)
            .and_modify(|v| *v = (*v).max(version))
            .or_insert(version);
    }
    pub(super) fn note_pending(&mut self, region: u32, entry: TxLogEntry) {
        self.pending.push((region, entry));
    }
    pub(super) fn append(&mut self, other: Self) {
        self.pending.extend(other.pending);
        self.committed_entries.extend(other.committed_entries);
        for (logical, version) in other.committed {
            self.note_floor(logical, version);
        }
    }
    pub(super) fn is_required(&self, logical: u64, version: u32) -> bool {
        self.committed
            .get(&logical)
            .is_none_or(|committed| version > *committed)
    }
    pub(super) fn materialize_region(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
    ) -> Result<Vec<RecoveredTMemoryUndoRollback>> {
        for (source_region, entry) in core::mem::take(&mut self.committed_entries) {
            ensure!(
                source_region == region,
                "committed undo metadata belongs to another region"
            );
            validate_retained_committed_undo(view, entry)?;
        }
        let mut result = Vec::new();
        for (source_region, entry) in core::mem::take(&mut self.pending) {
            ensure!(
                source_region == region,
                "undo metadata materialized against another region"
            );
            if self.is_required(entry.logical_id, entry.version) {
                result.extend(materialize_required(view, entry)?);
            }
        }
        Ok(result)
    }
    pub(super) fn materialize_backends(
        &mut self,
        readers: &BTreeMap<u32, MappedGcReadBackend>,
        block_bases: &BTreeMap<u32, u32>,
    ) -> Result<Vec<RecoveredTMemoryUndoRollback>> {
        for (region, entry) in core::mem::take(&mut self.committed_entries) {
            let backend = readers
                .get(&region)
                .context("committed undo region has no mapped source")?;
            validate_retained_committed_undo(&BlockRegionBackendView::new(backend), entry)?;
        }
        let mut result = Vec::new();
        for (region, entry) in core::mem::take(&mut self.pending) {
            if !self.is_required(entry.logical_id, entry.version) {
                continue;
            }
            let backend = readers
                .get(&region)
                .context("required undo region has no mapped source")?;
            let view = BlockRegionBackendView::new(backend);
            let base = *block_bases
                .get(&region)
                .context("required undo region has no composite offset")?;
            for mut rollback in materialize_required(&view, entry)? {
                rollback.data_block = rollback
                    .data_block
                    .checked_add(base)
                    .context("merged undo data block overflow")?;
                result.push(rollback);
            }
        }
        Ok(result)
    }
}
fn materialize_required(
    view: &BlockRegionBackendView<'_>,
    entry: TxLogEntry,
) -> Result<Vec<RecoveredTMemoryUndoRollback>> {
    ensure!(
        validate_entry_data_block(view, entry)?,
        "required uncovered tmemory undo body is missing or reused"
    );
    loose_end_tmemory_undo_rollbacks(view, &DataChunkIndex, vec![entry])
}

// A retained body header must justify the undo role whose committed metadata
// can suppress an older rollback. A legitimately retired/reused body is not
// needed after its final LP. Read only framing/header, never clone its payload.
fn validate_retained_committed_undo(
    view: &BlockRegionBackendView<'_>,
    entry: TxLogEntry,
) -> Result<()> {
    let meta = view.block_meta(entry.data_block)?;
    if !meta.is_active_or_sealed()? || meta.generation != entry.data_block_generation() {
        return Ok(());
    }
    ensure!(
        meta.kind()? == BlockKind::LinearUndo,
        "committed undo data block has wrong kind"
    );
    let (offset, tail) =
        DataChunkIndex.locate_data_record_offset(view, entry.data_block, entry.data_offset)?;
    let header_end = offset
        .checked_add(size_of::<TxDataRecordHeader>())
        .context("committed undo header overflow")?;
    ensure!(
        header_end <= tail,
        "committed undo header exceeds published tail"
    );
    let header =
        TxDataRecordHeader::from_bytes(&view.read(offset, size_of::<TxDataRecordHeader>())?)?;
    ensure!(
        header.role()? == TxDataRecordRole::TMemoryUndo,
        "committed tmemory undo data record has non-undo role"
    );
    ensure!(
        header.logical_id == entry.logical_id
            && header.version == entry.version
            && header.kind == PackedGranuleDomain::TMemory as u16,
        "committed tmemory undo header identity mismatch"
    );
    ensure!(
        header_end
            .checked_add(header.payload_len as usize)
            .is_some_and(|end| end <= tail),
        "committed undo payload exceeds published tail"
    );
    Ok(())
}

#[cfg(test)]
pub(crate) mod test_support;

mod validation;
pub(crate) use validation::UndoValidationCursor;
#[cfg(test)]
mod tests;
