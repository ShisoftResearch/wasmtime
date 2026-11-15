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
    /// Highest pending version ever noted; survives materialization.
    max_pending_version: u32,
    /// Committed Redo after-images, by source region.
    redo_committed: Vec<(u32, TxLogEntry)>,
    /// Highest Redo version noted, committed or not.
    max_redo_version: u32,
    /// Object images (Undo/Redo in-place homes), kept apart from linear
    /// memory: uncommitted undo images and committed redo images.
    object_undo_pending: Vec<(u32, TxLogEntry)>,
    object_redo_committed: Vec<(u32, TxLogEntry)>,
}

/// A home repair found by recovery: write `record` over the home of the
/// object `logical_id` names (Undo: its before-image; Redo: its after-image).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecoveredObjectHomeRepair {
    pub(crate) logical_id: u64,
    pub(crate) object_id: u64,
    pub(crate) record: Vec<u8>,
}

/// Whether an undo image body may declare `kind` for `logical_id`. Linear
/// memory is always accepted, as before in-place homes existed; an object kind
/// (in-place object homes) must match the domain encoded in the logical id.
pub(super) fn undo_image_kind_matches(logical_id: u64, kind: u16) -> bool {
    if kind == PackedGranuleDomain::TMemory as u16 {
        return true;
    }
    match packed_granule_domain(logical_id) {
        Ok(domain @ (PackedGranuleDomain::TStruct | PackedGranuleDomain::TArray)) => {
            kind == domain as u16
        }
        _ => false,
    }
}

fn is_object_image(entry: &TxLogEntry) -> bool {
    matches!(
        packed_granule_domain(entry.logical_id),
        Ok(PackedGranuleDomain::TStruct | PackedGranuleDomain::TArray)
    )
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
        self.max_pending_version = self.max_pending_version.max(entry.version);
        if is_object_image(&entry) {
            self.object_undo_pending.push((region, entry));
        } else {
            self.pending.push((region, entry));
        }
    }
    pub(super) fn note_redo_committed(&mut self, region: u32, entry: TxLogEntry) {
        self.max_redo_version = self.max_redo_version.max(entry.version);
        if is_object_image(&entry) {
            self.object_redo_committed.push((region, entry));
        } else {
            self.redo_committed.push((region, entry));
        }
    }
    /// Home repairs for in-place objects in one region, before any object body
    /// is read. Undo: for each object, its oldest uncommitted image not
    /// superseded by a committed one (the same floor rule as linear memory).
    /// Redo: its newest committed image, if that body is still present; a
    /// retired newest body was installed already.
    pub(super) fn object_home_repairs(
        &self,
        view: &BlockRegionBackendView<'_>,
    ) -> Result<Vec<RecoveredObjectHomeRepair>> {
        let mut oldest_undo = BTreeMap::<u64, TxLogEntry>::new();
        for &(_, entry) in &self.object_undo_pending {
            if !self.is_required(entry.logical_id, entry.version) {
                continue;
            }
            match oldest_undo.get(&entry.logical_id) {
                Some(current) if current.version <= entry.version => {}
                _ => {
                    oldest_undo.insert(entry.logical_id, entry);
                }
            }
        }
        let mut newest_redo = BTreeMap::<u64, TxLogEntry>::new();
        for &(_, entry) in &self.object_redo_committed {
            match newest_redo.get(&entry.logical_id) {
                Some(current) if current.version == entry.version => {
                    bail!("two committed redo images share one object image version")
                }
                Some(current) if current.version > entry.version => {}
                _ => {
                    newest_redo.insert(entry.logical_id, entry);
                }
            }
        }
        ensure!(
            oldest_undo.is_empty() || newest_redo.is_empty(),
            "a store holds both undo and redo object images"
        );
        let mut repairs = Vec::new();
        for (entry, role, required) in oldest_undo
            .into_values()
            .map(|e| (e, TxDataRecordRole::TMemoryUndo, true))
            .chain(
                newest_redo
                    .into_values()
                    .map(|e| (e, TxDataRecordRole::RedoImage, false)),
            )
        {
            if !validate_entry_data_block(view, entry)? {
                // A required undo image must still exist; a redo image whose
                // body is retired was already installed.
                ensure!(!required, "required object undo image is missing or reused");
                continue;
            }
            let (_, object_id) = unpack_object_granule_id(entry.logical_id)?;
            let mut record = None;
            with_publication_payload(
                view,
                &DataChunkIndex,
                entry.data_block,
                entry.data_offset,
                &mut |header, _, bytes| {
                    ensure!(
                        header.role()? == role
                            && header.logical_id == entry.logical_id
                            && header.version == entry.version,
                        "object image record does not match its log entry"
                    );
                    record = Some(bytes.to_vec());
                    Ok(())
                },
            )?;
            repairs.push(RecoveredObjectHomeRepair {
                logical_id: entry.logical_id,
                object_id,
                record: record.context("object image did not observe its payload")?,
            });
        }
        Ok(repairs)
    }
    pub(super) fn note_redo_pending(&mut self, entry: TxLogEntry) {
        self.max_redo_version = self.max_redo_version.max(entry.version);
    }
    /// Redo replays for one region; see `tmemory_redo_replays`.
    pub(super) fn materialize_redo_region(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
    ) -> Result<Vec<RecoveredTMemoryUndoRollback>> {
        let entries = core::mem::take(&mut self.redo_committed)
            .into_iter()
            .map(|(source, entry)| {
                ensure!(source == region, "redo metadata belongs to another region");
                Ok(entry)
            })
            .collect::<Result<Vec<_>>>()?;
        tmemory_redo_replays(view, &DataChunkIndex, &entries)
    }
    /// Redo replays across regions, grouped by the region holding each body.
    pub(super) fn materialize_redo_backends(
        &mut self,
        readers: &BTreeMap<u32, MappedGcReadBackend>,
        block_bases: &BTreeMap<u32, u32>,
    ) -> Result<Vec<RecoveredTMemoryUndoRollback>> {
        // The newest image of a granule decides; compare across regions first.
        let mut newest = BTreeMap::<u64, (u32, TxLogEntry)>::new();
        for (region, entry) in core::mem::take(&mut self.redo_committed) {
            match newest.get(&entry.logical_id) {
                Some((_, current)) if current.version == entry.version => {
                    bail!("two committed redo images share one tmemory granule version")
                }
                Some((_, current)) if current.version > entry.version => {}
                _ => {
                    newest.insert(entry.logical_id, (region, entry));
                }
            }
        }
        let mut result = Vec::new();
        for (region, entry) in newest.into_values() {
            let backend = readers
                .get(&region)
                .context("redo region has no mapped source")?;
            let view = BlockRegionBackendView::new(backend);
            let base = *block_bases
                .get(&region)
                .context("redo region has no composite offset")?;
            for mut replay in tmemory_redo_replays(&view, &DataChunkIndex, &[entry])? {
                replay.data_block = replay
                    .data_block
                    .checked_add(base)
                    .context("merged redo data block overflow")?;
                result.push(replay);
            }
        }
        Ok(result)
    }
    pub(super) fn append(&mut self, other: Self) {
        self.object_undo_pending.extend(other.object_undo_pending);
        self.object_redo_committed.extend(other.object_redo_committed);
        self.max_redo_version = self.max_redo_version.max(other.max_redo_version);
        self.redo_committed.extend(other.redo_committed);
        self.max_pending_version = self.max_pending_version.max(other.max_pending_version);
        self.pending.extend(other.pending);
        self.committed_entries.extend(other.committed_entries);
        for (logical, version) in other.committed {
            self.note_floor(logical, version);
        }
    }
    /// An uncommitted undo image was noted (versions start at 1).
    pub(super) fn has_pending(&self) -> bool {
        self.max_pending_version > 0
    }
    /// Highest undo version in the log over every granule, committed or not.
    /// Every later undo record must carry a larger version: a committed floor
    /// at or above it would suppress its rollback, and an equal pending version
    /// would make two rollbacks for one granule ambiguous
    /// (see `TMemory::granule_version_floor`).
    pub(super) fn max_logged_version(&self) -> u32 {
        let committed = self.committed.values().copied().max().unwrap_or(0);
        committed
            .max(self.max_pending_version)
            .max(self.max_redo_version)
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
            && undo_image_kind_matches(entry.logical_id, header.kind),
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
