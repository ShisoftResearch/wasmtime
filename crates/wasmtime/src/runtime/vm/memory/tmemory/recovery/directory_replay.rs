//! Authoritative directory base plus committed application and relocation tails.
use super::committed_scan::{CommittedScanEvent, CommittedStreamCursor, ScanStatus};
use super::object_index::{FileObjectDirectory, ObjectReplayBuilder};
use super::*;
use crate::runtime::transaction::durable_gc::directory::{DirectoryCursor, DirectoryRoot};
use crate::runtime::transaction::persist::{
    DirectoryCheckpointManifest, DirectoryCutRoot, GC_DIRECTORY_STREAM, GcManifestCandidate,
    GcManifestScanCursor, GcPageReader,
};

pub(super) struct DirectoryRecovery {
    pub(super) manifest: DirectoryCheckpointManifest,
    pub(super) anchor: GcManifestCandidate,
    reader: GcPageReader,
}

pub(super) fn discover(view: &BlockRegionBackendView<'_>) -> Result<Option<DirectoryRecovery>> {
    let reader = GcPageReader::from_region_view(view)?;
    let mut scan = GcManifestScanCursor::default();
    let mut latest: Option<GcManifestCandidate> = None;
    loop {
        let progress = reader.scan_directory_manifests_step(&mut scan, 64)?;
        for next in progress.candidates {
            if let Some(old) = latest {
                let old_key = (old.position.block_sequence, old.position.entry);
                let next_key = (next.position.block_sequence, next.position.entry);
                ensure!(
                    old_key != next_key
                        || (old.reference == next.reference && old.position == next.position),
                    "conflicting directory manifest log identity"
                );
                if next_key <= old_key {
                    continue;
                }
            }
            latest = Some(next);
        }
        if progress.done {
            break;
        }
    }
    let Some(anchor) = latest else {
        return Ok(None);
    };
    // Latest commit is selected before body decode; a bad newest root is fatal.
    let manifest = DirectoryCheckpointManifest::decode(&reader.read_page(anchor.reference)?)?;
    let incarnation = view.storage_incarnation()?;
    ensure!(
        (manifest.incarnation_high, manifest.incarnation_low)
            == (incarnation.high, incarnation.low)
            && manifest.generation == anchor.reference.epoch,
        "selected directory manifest identity mismatch"
    );
    let mut pages = reader.clone();
    let cuts = DirectoryCutRoot {
        root: manifest.cuts_root,
        count: manifest.cuts_count,
    };
    cuts.validate(&mut pages)?;
    let mut previous = None;
    for ordinal in 0..cuts.count {
        let cut = cuts.entry_at(&mut pages, ordinal)?;
        ensure!(
            cut.region == 0
                && super::closed_cuts::is_application_log_stream(cut.stream)
                && previous.is_none_or(|old| old < cut.stream),
            "invalid directory cut ordering or scope"
        );
        cut.validate(view, 0)?;
        previous = Some(cut.stream);
    }
    if let Some(cut) = manifest.relocation_cut {
        cut.validate(view, 0)?;
    }
    Ok(Some(DirectoryRecovery {
        manifest,
        anchor,
        reader,
    }))
}

pub(super) fn replay(
    view: &BlockRegionBackendView<'_>,
    streams: &[RecoveredStream],
    authority: &DirectoryRecovery,
) -> Result<(
    RecoveryPhaseResult<Vec<StreamReplay>>,
    Arc<external_index::FileWinnerIndex>,
    Arc<FileObjectDirectory>,
)> {
    let mut objects = ObjectReplayBuilder::new(4096)?;
    let m = authority.manifest;
    let root = DirectoryRoot {
        root: m.directory_root,
        count: m.directory_count,
    };
    let mut reader = authority.reader.clone();
    let mut base = DirectoryCursor::default();
    // Full raw traversal establishes canonical ordering/count coverage. Neither
    // this validation nor insertion touches potentially retired object bytes.
    while !base.step(&mut reader, root, 64, &mut |entry| {
        ensure!(
            entry.source.region == 0
                && (entry.source.incarnation_high, entry.source.incarnation_low)
                    == (m.incarnation_high, m.incarnation_low)
                && entry.source.object < m.allocation_frontier
                && entry.directory_version <= m.directory_frontier,
            "directory entry exceeds checkpoint identity or highwater"
        );
        objects.base(entry)
    })? {}
    let mut relocations = relocations::RelocationScanCursor::after(m.relocation_cut);
    while !relocations.step_records(view, 64, &mut |record, order| {
        objects.relocation(record, order)
    })? {}
    let cuts = DirectoryCutRoot {
        root: m.cuts_root,
        count: m.cuts_count,
    };
    let mut nonobjects = external_index::ExternalWinnerBuilder::new(&std::env::temp_dir(), 4096)?;
    let mut replays = Vec::with_capacity(streams.len());
    for stream in streams {
        let cut = if super::closed_cuts::is_application_log_stream(stream.stream_id) {
            cuts.get(&mut reader, 0, stream.stream_id)?
        } else {
            None
        };
        replays.push(replay_stream(
            view,
            stream,
            cut,
            &mut objects,
            &mut nonobjects,
        )?);
    }
    let objects = objects.finish(authority.reader.clone(), m.directory_frontier)?;
    let mut merge = nonobjects.finish()?;
    while !merge.step(1024)? {}
    Ok((
        RecoveryPhaseResult {
            value: replays,
            #[cfg(test)]
            worker_nodes: Vec::new(),
        },
        merge
            .index()
            .context("nonobject recovery index incomplete")?,
        objects,
    ))
}

fn replay_stream(
    view: &BlockRegionBackendView<'_>,
    stream: &RecoveredStream,
    cut: Option<super::closed_cuts::ClosedLogPosition>,
    objects: &mut ObjectReplayBuilder,
    nonobjects: &mut external_index::ExternalWinnerBuilder,
) -> Result<StreamReplay> {
    let mut replay = StreamReplay::default();
    if matches!(
        stream.stream_id,
        GC_DIRECTORY_STREAM
            | crate::runtime::transaction::PAGED_GC_STREAM
            | crate::runtime::transaction::GC_RELOCATION_STREAM
    ) {
        return Ok(replay);
    }
    let mut scan = CommittedStreamCursor::new(view.storage_incarnation()?, stream.stream_id);
    let mut final_is_gc = false;
    loop {
        let result = scan.step(view, stream, 128, &mut |event| {
            match event {
                CommittedScanEvent::Begin { .. } => {
                    final_is_gc = false;
                }
                CommittedScanEvent::Commit { .. } => {
                    if !final_is_gc {
                        replay.application_commits = replay
                            .application_commits
                            .checked_add(1)
                            .context("application frontier count overflow")?;
                    }
                }
                CommittedScanEvent::Entry {
                    entry, position, ..
                } => {
                    let role = entry.role()?;
                    final_is_gc = role == TxLogEntryRole::Gc;
                    if role == TxLogEntryRole::TObjectPub
                        && matches!(
                            packed_granule_domain(entry.logical_id),
                            Ok(PackedGranuleDomain::TStruct | PackedGranuleDomain::TArray)
                        )
                    {
                        // This callback only runs after a final LP was found.
                        // Coverage precedes redirect, generation and payload reads.
                        if let Some(cut) = cut {
                            if cut.covers_entry(position, 0)? {
                                return Ok(());
                            }
                        }
                        return objects.publication(entry);
                    }
                    if !validate_entry_data_block(view, entry)? {
                        ensure!(
                            role != TxLogEntryRole::Gc,
                            "committed GC data generation or block kind mismatch"
                        );
                        return Ok(());
                    }
                    validate_committed_entry(view, &DataChunkIndex, entry)?;
                    if role == TxLogEntryRole::TObjectPub {
                        nonobjects.push(RecoveryWinner {
                            logical_id: entry.logical_id,
                            version: entry.version,
                            data_block: entry.data_block,
                            data_offset: entry.data_offset,
                        })?;
                    } else if role == TxLogEntryRole::Gc {
                        with_publication_payload(
                            view,
                            &DataChunkIndex,
                            entry.data_block,
                            entry.data_offset,
                            &mut |header, _, payload| {
                                validate_gc_record_blocks(view, entry, payload.len())?;
                                replay.gc_records.push(RecoveredGcRecord::decode(
                                    header,
                                    payload,
                                    stream.stream_id,
                                    entry,
                                )?);
                                Ok(())
                            },
                        )?;
                    }
                }
            }
            Ok(())
        })?;
        if result.status != ScanStatus::More {
            break;
        }
    }
    // Legacy undo output remains resident. Retain only undo records here, never
    // a transaction-sized vector of object publications or payloads.
    let mut pending_id = None;
    let mut undo = Vec::new();
    for &block in &stream.log_blocks {
        let header = view.log_block_header(block)?;
        for ordinal in 0..header.entry_count {
            let entry = view.log_block_entry(block, ordinal)?;
            ensure!(entry.validate_crc32(), "corrupt undo replay log entry");
            if pending_id.is_some_and(|old| old != txid(entry)) {
                replay
                    .tmemory_undo_rollbacks
                    .extend(loose_end_tmemory_undo_rollbacks(
                        view,
                        &DataChunkIndex,
                        core::mem::take(&mut undo),
                    )?);
            }
            pending_id = Some(txid(entry));
            if entry.role()? == TxLogEntryRole::TMemoryUndo {
                undo.push(entry);
            }
            if is_final_lp(entry) {
                undo.clear();
                pending_id = None;
            }
        }
    }
    replay
        .tmemory_undo_rollbacks
        .extend(loose_end_tmemory_undo_rollbacks(
            view,
            &DataChunkIndex,
            undo,
        )?);
    Ok(replay)
}
