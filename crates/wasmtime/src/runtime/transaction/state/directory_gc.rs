//! Post-mark directory publication and dependency retirement under GC admission.
//! The completed collector is dropped while either directory/cut builder is live.
//! Only after both builders release their buffers is the collector recovered.

use super::super::durable_gc::directory::{
    DirectoryBuilder, DirectoryEntry, DirectoryRoot, SnapshotDirectory,
};
use super::super::durable_gc::page_store::GcPageStore;
use super::*;
use crate::runtime::vm::block_region::DirectoryCutsCaptureCursor;

// One bounded builder, the bounded cut scanner, and addressed page scratch.
// The mark collector is absent while this reserve is in use.
pub(super) const MIN_METADATA_CACHE_BYTES: usize =
    durable_gc::directory::MAX_BUILDER_BYTES + 64 * 1024;

#[derive(Debug, Clone, Copy)]
enum Phase {
    Discover,
    Objects,
    SealObjects,
    Cuts,
    SealCuts,
    Validate,
    Publish,
    Install,
    Drain,
    Reconcile,
    ReleaseRecords,
    RecoverProof,
    WholeDead,
    Mixed,
    Dependencies,
    PgcHistory,
    Complete,
}

#[cfg(test)]
thread_local! {
    static FAIL_AFTER_DIRECTORY_DRAIN: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) struct DirectoryDrainFailureGuard(bool);

#[cfg(test)]
impl Drop for DirectoryDrainFailureGuard {
    fn drop(&mut self) {
        FAIL_AFTER_DIRECTORY_DRAIN.with(|flag| flag.set(self.0));
    }
}

#[derive(Debug)]
enum ReplayPhase {
    PriorDrain,
    Install,
    Drain,
    Slots,
    Records,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PublicationResolution {
    PreserveRuntime,
    ReplayCommitted,
}

/// Keep publication provenance after dropping a poisoned maintenance cycle.
/// A failed call may have committed, but a failure before the LP must not
/// replace still-valid process-local directory version assignments with replay's
/// independently reconstructed versions.
#[derive(Debug)]
pub(crate) struct DirectoryPublicationAttempt {
    epoch: u64,
    manifest: persist::DirectoryCheckpointManifest,
    previous: Option<persist::GcManifestCandidate>,
    previous_manifest: Option<persist::DirectoryCheckpointManifest>,
    acknowledged: Option<persist::GcManifestCandidate>,
    scan: persist::GcManifestScanCursor,
    latest: Option<persist::GcManifestCandidate>,
}

impl DirectoryPublicationAttempt {
    fn new(
        epoch: u64,
        manifest: persist::DirectoryCheckpointManifest,
        previous: Option<persist::GcManifestCandidate>,
        previous_manifest: Option<persist::DirectoryCheckpointManifest>,
    ) -> Self {
        Self {
            epoch,
            manifest,
            previous,
            previous_manifest,
            acknowledged: None,
            scan: Default::default(),
            latest: None,
        }
    }

    fn classify(
        &self,
        latest: Option<(
            persist::GcManifestCandidate,
            persist::DirectoryCheckpointManifest,
        )>,
    ) -> Result<PublicationResolution> {
        let head = latest.map(|(anchor, _)| anchor);
        if head == self.previous {
            ensure!(
                self.acknowledged.is_none(),
                "acknowledged directory checkpoint disappeared before maintenance replay"
            );
            ensure!(
                latest.map(|(_, manifest)| manifest) == self.previous_manifest,
                "previous directory checkpoint body changed during publication recovery"
            );
            // No post-publication phase can run without an acknowledged receipt.
            return Ok(PublicationResolution::PreserveRuntime);
        }
        let (anchor, manifest) = latest.context("attempted directory checkpoint is missing")?;
        ensure!(
            manifest == self.manifest,
            "latest directory checkpoint does not match the attempted publication"
        );
        ensure!(
            self.previous.is_none_or(
                |old| (anchor.position.block_sequence, anchor.position.entry)
                    > (old.position.block_sequence, old.position.entry)
            ),
            "attempted directory checkpoint did not advance its previous head"
        );
        ensure!(
            self.acknowledged.is_none_or(|receipt| receipt == anchor),
            "latest directory checkpoint differs from its acknowledged receipt"
        );
        Ok(PublicationResolution::ReplayCommitted)
    }

    fn step(&mut self, log: &TxDurableLog, work: usize) -> Result<Option<PublicationResolution>> {
        let progress = log.scan_directory_manifests_step(&mut self.scan, work)?;
        for candidate in progress.candidates {
            if let Some(old) = self.latest {
                let key = (candidate.position.block_sequence, candidate.position.entry);
                let old_key = (old.position.block_sequence, old.position.entry);
                ensure!(
                    key != old_key || candidate == old,
                    "conflicting directory manifests during publication recovery"
                );
                if key <= old_key {
                    continue;
                }
            }
            self.latest = Some(candidate);
        }
        if !progress.done {
            return Ok(None);
        }
        let selected = self
            .latest
            .map(|anchor| {
                // Always decode the newest committed body, even when its anchor is
                // unchanged. Corruption is not evidence that the attempt was absent.
                let manifest = persist::DirectoryCheckpointManifest::decode(
                    &log.read_gc_page_ref(anchor.reference)?,
                )?;
                ensure!(
                    manifest.generation == anchor.reference.epoch
                        && (manifest.incarnation_high, manifest.incarnation_low)
                            == (
                                anchor.reference.incarnation_high,
                                anchor.reference.incarnation_low
                            ),
                    "directory publication recovery identity mismatch"
                );
                Ok((anchor, manifest))
            })
            .transpose()?;
        self.classify(selected).map(Some)
    }

    fn restart_scan(&mut self) {
        self.scan = Default::default();
        self.latest = None;
    }
}

/// A resolved durable snapshot is retained across bounded reconciliation steps.
/// It is never replaced by a raw checkpoint root lacking its application tail.
#[derive(Debug)]
pub(crate) struct RuntimeDirectoryReplay {
    index: Arc<dyn PersistentWinnerDirectory>,
    allocation_frontier: u64,
    directory_frontier: u64,
    phase: ReplayPhase,
    slots: super::super::object_table::ObjectSlotCursor,
    records: usize,
}

impl RuntimeDirectoryReplay {
    pub(super) fn new(
        index: Arc<dyn PersistentWinnerDirectory>,
        allocation_frontier: u64,
        directory_frontier: u64,
    ) -> Self {
        Self {
            index,
            allocation_frontier,
            directory_frontier,
            phase: ReplayPhase::PriorDrain,
            slots: Default::default(),
            records: 0,
        }
    }
}

pub(crate) struct RuntimeDirectoryGc {
    epoch: u64,
    marked: u64,
    pgc_anchor: persist::GcManifestCandidate,
    phase: Phase,
    scan: persist::GcManifestScanCursor,
    previous: Option<persist::GcManifestCandidate>,
    previous_manifest: Option<persist::DirectoryCheckpointManifest>,
    session: Option<persist::DirectoryCheckpointSession>,
    objects: Option<DirectoryBuilder>,
    after: Option<ObjectId>,
    source: Option<(DirectoryEntry, persist::DirectorySourceValidationCursor)>,
    directory: Option<DirectoryRoot>,
    cut_capture: Option<DirectoryCutsCaptureCursor>,
    cut_builder: Option<persist::DirectoryCutBuilder>,
    cuts: Option<persist::DirectoryCutRoot>,
    manifest: Option<persist::DirectoryCheckpointManifest>,
    validation: persist::DirectoryCheckpointValidationCursor,
    authority: Option<persist::CommittedDirectoryCheckpoint>,
    slots: super::super::object_table::ObjectSlotCursor,
    records: usize,
    collector: Option<PagedDurableGc>,
    whole_dead: persist::GcObjectRetirementCursor,
    cleaner: durable_gc::cleaner::MixedChunkCleaner,
    dependencies: Option<persist::DirectoryRetirementCursor>,
    history: persist::GcHistoryRetirementCursor,
}

impl core::fmt::Debug for RuntimeDirectoryGc {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RuntimeDirectoryGc")
            .field("epoch", &self.epoch)
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

/// Counts actual payload submitted to the addressed storage adapter, excluding
/// its envelope. Builder counters include framing and cannot be used directly.
struct CountedPages<'a, T> {
    inner: T,
    payload: &'a mut u64,
    directory: Option<(&'a mut u64, &'a mut u64)>,
}
impl<T: GcPageStore> GcPageStore for CountedPages<'_, T> {
    fn read_page(&mut self, r: GcPageRef) -> Result<Vec<u8>> {
        self.inner.read_page(r)
    }
    fn append_page(&mut self, bytes: &[u8]) -> Result<GcPageRef> {
        let reference = self.inner.append_page(bytes)?;
        *self.payload += bytes.len() as u64;
        if let Some((pages, payload)) = &mut self.directory {
            **pages += 1;
            **payload += bytes.len() as u64;
        }
        Ok(reference)
    }
    fn publish(&mut self, bytes: &[u8]) -> Result<GcPageRef> {
        self.inner.publish(bytes)
    }
}

impl RuntimeDirectoryGc {
    pub(super) fn from_completed(cycle: RuntimePagedGc) -> Result<Self> {
        ensure!(
            cycle.collector.complete() && cycle.cleanup.done && cycle.directory_done,
            "directory checkpoint requires completed mark and logical cleanup"
        );
        let epoch = cycle.collector.epoch();
        let marked = cycle.collector.report().discovered;
        let anchor = cycle
            .anchor
            .context("directory checkpoint has no completed GC anchor")?;
        // Explicitly free the collector before allocating either builder.
        drop(cycle);
        Ok(Self {
            epoch,
            marked,
            pgc_anchor: anchor,
            phase: Phase::Discover,
            scan: Default::default(),
            previous: None,
            previous_manifest: None,
            session: None,
            objects: None,
            after: None,
            source: None,
            directory: None,
            cut_capture: None,
            cut_builder: None,
            cuts: None,
            manifest: None,
            validation: Default::default(),
            authority: None,
            slots: Default::default(),
            records: 0,
            collector: None,
            whole_dead: Default::default(),
            cleaner: durable_gc::cleaner::MixedChunkCleaner::new(epoch),
            dependencies: None,
            history: persist::GcHistoryRetirementCursor::new(anchor),
        })
    }

    fn step(
        &mut self,
        state: &mut TransactionState,
        objects: &mut ObjectTable,
        config: TransactionPersistentGcConfig,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<()> {
        let runtime = state
            .shared_region_runtime
            .as_ref()
            .context("directory checkpoint has no shared runtime")?
            .clone();
        runtime.ensure_quiescent_cleaner_admission()?;
        // Caps also bound scan result vectors and callback bursts. One logical
        // lookup may descend a bounded tree; this is not a page-I/O count.
        let work = config.slice_work.min(config.metadata_work).min(64) as usize;
        if let Some(collector) = &mut self.collector {
            collector.set_config(paged_gc_config(config)?)?;
        }
        match self.phase {
            Phase::Discover => {
                let scan = state
                    .durable_log
                    .scan_directory_manifests_step(&mut self.scan, work)?;
                for candidate in scan.candidates {
                    if let Some(old) = self.previous {
                        ensure!(
                            (candidate.position.block_sequence, candidate.position.entry)
                                != (old.position.block_sequence, old.position.entry)
                                || candidate == old,
                            "conflicting directory manifests at the same logical log position"
                        );
                    }
                    if self.previous.is_none_or(|old| {
                        (candidate.position.block_sequence, candidate.position.entry)
                            > (old.position.block_sequence, old.position.entry)
                    }) {
                        self.previous = Some(candidate);
                    }
                }
                if scan.done {
                    self.previous_manifest = self
                        .previous
                        .map(|candidate| {
                            let manifest = persist::DirectoryCheckpointManifest::decode(
                                &state.durable_log.read_gc_page_ref(candidate.reference)?,
                            )?;
                            ensure!(
                                manifest.generation == candidate.reference.epoch
                                    && (manifest.incarnation_high, manifest.incarnation_low)
                                        == (
                                            candidate.reference.incarnation_high,
                                            candidate.reference.incarnation_low
                                        ),
                                "directory manifest publication identity mismatch"
                            );
                            Ok(manifest)
                        })
                        .transpose()?;
                    let generation = self.previous_manifest.map_or(Ok(1), |m| {
                        m.generation
                            .checked_add(1)
                            .context("directory generation exhausted")
                    })?;
                    self.session = Some(state.durable_log.begin_directory_checkpoint(generation)?);
                    let previous = self.previous_manifest.map(|manifest| DirectoryRoot {
                        root: manifest.directory_root,
                        count: manifest.directory_count,
                    });
                    let mut reader = state.durable_log.gc_page_reader()?;
                    self.objects = Some(DirectoryBuilder::with_previous(&mut reader, previous)?);
                    self.phase = Phase::Objects;
                }
            }
            Phase::Objects => self.capture_objects(state, &runtime, work, report)?,
            Phase::SealObjects => {
                let session = self.session.as_mut().context("directory session missing")?;
                let mut pages = CountedPages {
                    inner: state.durable_log.directory_page_store(session)?,
                    payload: &mut report.durable_metadata_bytes,
                    directory: Some((
                        &mut report.directory_pages_written,
                        &mut report.directory_payload_bytes,
                    )),
                };
                let builder = self.objects.as_mut().context("directory builder missing")?;
                let reused_before = builder.reused_pages();
                self.directory = Some(builder.finish(&mut pages)?);
                report.directory_pages_reused += builder.reused_pages() - reused_before;
                builder.release_buffers()?;
                self.objects = None;
                self.cut_capture = Some(DirectoryCutsCaptureCursor::new(
                    crate::runtime::vm::StorageIncarnation {
                        high: session.incarnation_high,
                        low: session.incarnation_low,
                    },
                    0,
                    self.previous_manifest.and_then(|m| m.relocation_cut),
                )?);
                self.cut_builder = Some(persist::DirectoryCutBuilder::new());
                self.phase = Phase::Cuts;
            }
            Phase::Cuts => {
                let reader = state.durable_log.gc_page_reader()?;
                let session = self.session.as_mut().context("directory session missing")?;
                let mut pages = CountedPages {
                    inner: state.durable_log.directory_page_store(session)?,
                    payload: &mut report.durable_metadata_bytes,
                    directory: None,
                };
                let builder = self.cut_builder.as_mut().context("cut builder missing")?;
                let capture = self.cut_capture.as_mut().context("cut capture missing")?;
                let done = reader.with_region_view(0, |view| {
                    capture.step(view, work, &mut |cut| builder.push(&mut pages, cut))
                })?;
                if done {
                    self.phase = Phase::SealCuts;
                }
            }
            Phase::SealCuts => {
                let session = self.session.as_mut().context("directory session missing")?;
                let capture = self.cut_capture.as_ref().context("cut capture missing")?;
                state
                    .durable_log
                    .certify_directory_capture(session, capture)?;
                let relocation_cut = capture.relocation_cut()?;
                let mut pages = CountedPages {
                    inner: state.durable_log.directory_page_store(session)?,
                    payload: &mut report.durable_metadata_bytes,
                    directory: None,
                };
                let builder = self.cut_builder.as_mut().context("cut builder missing")?;
                let cuts = builder.finish(&mut pages)?;
                builder.release_buffers()?;
                self.cut_builder = None;
                self.cut_capture = None;
                self.cuts = Some(cuts);
                let directory = self.directory.context("directory root missing")?;
                self.manifest = Some(persist::DirectoryCheckpointManifest {
                    incarnation_high: session.incarnation_high,
                    incarnation_low: session.incarnation_low,
                    generation: session.generation,
                    directory_root: directory.root,
                    directory_count: directory.count,
                    cuts_root: cuts.root,
                    cuts_count: cuts.count,
                    relocation_cut,
                    allocation_frontier: runtime.persistent_object_allocation_frontier()?,
                    directory_frontier: runtime.persistent_directory_frontier()?,
                });
                self.phase = Phase::Validate;
            }
            Phase::Validate => {
                if state.durable_log.validate_directory_checkpoint_step(
                    self.session.as_mut().context("directory session missing")?,
                    self.manifest.context("directory manifest missing")?,
                    &mut self.validation,
                    work,
                )? {
                    self.phase = Phase::Publish;
                }
            }
            Phase::Publish => {
                let manifest = self.manifest.context("directory manifest missing")?;
                ensure!(
                    state.gc_directory_publication.is_none(),
                    "previous directory publication outcome is unresolved"
                );
                state.gc_directory_publication = Some(DirectoryPublicationAttempt::new(
                    self.epoch,
                    manifest,
                    self.previous,
                    self.previous_manifest,
                ));
                self.authority = Some(state.durable_log.publish_directory_checkpoint(
                    self.session.as_mut().context("directory session missing")?,
                    manifest,
                )?);
                state
                    .gc_directory_publication
                    .as_mut()
                    .unwrap()
                    .acknowledged = Some(self.authority.as_ref().unwrap().anchor());
                self.session = None;
                report.durable_batches += 1;
                report.durable_metadata_bytes +=
                    persist::DirectoryCheckpointManifest::ENCODED_LEN as u64;
                self.phase = Phase::Install;
            }
            Phase::Install => {
                let manifest = self.manifest.context("directory manifest missing")?;
                let index = SnapshotDirectory::from_validated_checkpoint(
                    self.directory.context("directory root missing")?,
                    state.durable_log.gc_page_reader()?,
                )?;
                runtime.rebase_committed_persistent_winner_directory(
                    Arc::new(index),
                    manifest.allocation_frontier,
                    manifest.directory_frontier,
                )?;
                self.phase = Phase::Drain;
            }
            Phase::Drain => {
                if runtime.drain_rebased_directory_step(work)?.done {
                    self.phase = Phase::Reconcile;
                }
                #[cfg(test)]
                if FAIL_AFTER_DIRECTORY_DRAIN.with(|flag| flag.replace(false)) {
                    bail!("injected directory failure after a committed rebase drain step");
                }
            }
            Phase::Reconcile => {
                // Logical cleanup has already removed every dead loaded slot.
                // A missing surviving slot is an error, never a deletion hint.
                if objects
                    .reconcile_directory_slots_step(&mut self.slots, work, |_| Ok(false))?
                    .done
                {
                    self.phase = Phase::ReleaseRecords;
                }
            }
            Phase::ReleaseRecords => {
                if objects
                    .discard_obsolete_directory_records_step(&mut self.records, work)?
                    .done
                {
                    self.phase = Phase::RecoverProof;
                }
            }
            Phase::RecoverProof => {
                let mut reader = state.durable_log.gc_page_reader()?;
                self.collector = Some(PagedDurableGc::recover_ref(
                    &mut reader,
                    self.pgc_anchor.reference,
                    paged_gc_config(config)?,
                )?);
                ensure!(
                    self.collector.as_ref().unwrap().complete(),
                    "directory GC proof is unfinished"
                );
                self.phase = Phase::WholeDead;
            }
            Phase::WholeDead | Phase::Mixed | Phase::Dependencies | Phase::PgcHistory => {
                self.retire_step(state, objects, &runtime, work, report)?
            }
            Phase::Complete => {}
        }
        Ok(())
    }

    fn capture_objects(
        &mut self,
        state: &mut TransactionState,
        runtime: &TransactionRegionRuntime,
        work: usize,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<()> {
        let reader = state.durable_log.gc_page_reader()?;
        let before = report.durable_metadata_bytes;
        for _ in 0..work {
            if let Some((entry, cursor)) = &mut self.source {
                if !reader.validate_directory_source_step(entry.source, cursor, 1)? {
                    continue;
                }
                let mut pages = CountedPages {
                    inner: state.durable_log.directory_page_store(
                        self.session.as_mut().context("directory session missing")?,
                    )?,
                    payload: &mut report.durable_metadata_bytes,
                    directory: Some((
                        &mut report.directory_pages_written,
                        &mut report.directory_payload_bytes,
                    )),
                };
                let builder = self.objects.as_mut().context("directory builder missing")?;
                let reused_before = builder.reused_pages();
                builder.push(&mut pages, *entry)?;
                report.directory_pages_reused += builder.reused_pages() - reused_before;
                self.source = None;
                if report.durable_metadata_bytes != before {
                    break;
                }
                continue;
            }
            let Some((object, entry)) = runtime.next_persistent_directory_candidate(self.after)?
            else {
                self.phase = Phase::SealObjects;
                break;
            };
            self.after = Some(object);
            let Some(entry) = entry else {
                continue;
            };
            let location = &entry
                .record_source
                .as_ref()
                .context("current directory object has no durable source")?
                .location;
            let source = reader.describe_directory_source(PersistentRecoveredRecordLocation {
                object_id: object,
                version: entry.record_version,
                data_block: location.data_block,
                data_offset: location.data_offset,
                record_len: location.record_len,
            })?;
            ensure!(
                source.layout == entry.type_layout_id,
                "directory source layout differs from current entry"
            );
            self.source = Some((
                DirectoryEntry {
                    directory_version: entry.directory_version,
                    source,
                },
                Default::default(),
            ));
        }
        Ok(())
    }

    fn retire_step(
        &mut self,
        state: &mut TransactionState,
        objects: &mut ObjectTable,
        runtime: &TransactionRegionRuntime,
        work: usize,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<()> {
        let collector = self
            .collector
            .as_ref()
            .context("directory retirement has no GC proof")?;
        let mut reader = state.durable_log.gc_page_reader()?;
        match self.phase {
            Phase::WholeDead => {
                let retired = state.durable_log.retire_dead_object_chunks_step(
                    &mut self.whole_dead,
                    work,
                    &mut |id| {
                        Ok(id >= collector.view().birth_frontier
                            || collector.contains_live(&mut reader, id)?)
                    },
                )?;
                report.reclaimed_chunks.extend(retired.retired_data_chunks);
                if retired.done {
                    self.phase = Phase::Mixed;
                }
            }
            Phase::Mixed => {
                let cleaned = self.cleaner.step(
                    &mut state.durable_log,
                    objects,
                    runtime,
                    1,
                    &mut |_, id| {
                        Ok(id >= collector.view().birth_frontier
                            || collector.contains_live(&mut reader, id)?)
                    },
                )?;
                report.copied_objects += cleaned.copied_objects;
                report.copied_bytes += cleaned.copied_bytes;
                report.retained_oversize_chunks += cleaned.retained_oversize_chunks;
                report.reclaimed_chunks.extend(cleaned.reclaimed_chunks);
                if self.cleaner.complete() {
                    self.phase = Phase::Dependencies;
                }
            }
            Phase::Dependencies => {
                let authority = self
                    .authority
                    .as_ref()
                    .context("directory retirement authority missing")?;
                let cursor = self
                    .dependencies
                    .get_or_insert_with(|| persist::DirectoryRetirementCursor::new(authority));
                let directory = self.directory.context("directory root missing")?;
                let cuts = self.cuts.context("cut root missing")?;
                let mut sources = reader.clone();
                let retired = state.durable_log.retire_directory_dependencies_step(
                    authority,
                    cursor,
                    work,
                    &mut |r| {
                        if r.kind == 1 {
                            return Ok(r == authority.anchor().reference);
                        }
                        persist::directory_checkpoint_contains_page(&mut reader, directory, cuts, r)
                    },
                    &mut |source| directory.contains_source(&mut sources, source),
                )?;
                report.reclaimed_chunks.extend(retired.retired_data_chunks);
                if retired.done {
                    self.phase = Phase::PgcHistory;
                }
            }
            Phase::PgcHistory => {
                let (roots, _, frontier) = decode_paged_runtime_context(collector.context())?;
                let retired = state.durable_log.retire_gc_history_step(
                    &mut self.history,
                    work,
                    &mut |r| {
                        let payload = reader.read_page(r)?;
                        if context::is_context_page(&payload) {
                            context::contains_page_ref(&mut reader, roots, frontier, r)
                        } else {
                            collector.contains_page_ref(&mut reader, r)
                        }
                    },
                )?;
                report.reclaimed_chunks.extend(retired.retired_data_chunks);
                if retired.done {
                    self.phase = Phase::Complete;
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}

impl TransactionState {
    #[cfg(test)]
    pub(crate) fn fail_after_next_directory_drain_for_test() -> DirectoryDrainFailureGuard {
        DirectoryDrainFailureGuard(FAIL_AFTER_DIRECTORY_DRAIN.with(|flag| flag.replace(true)))
    }

    pub(super) fn resolve_directory_publication(
        &mut self,
        config: TransactionPersistentGcConfig,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<Option<PublicationResolution>> {
        let Some(attempt) = self.gc_directory_publication.as_mut() else {
            // Capture/validation errors preceded any directory publication or
            // physical cleanup. Rediscover durable state, but retain the current
            // runtime's source/version assignments while starting fresh capture.
            return Ok(Some(PublicationResolution::PreserveRuntime));
        };
        report.epoch = attempt.epoch;
        let work = config.slice_work.min(config.metadata_work).min(64) as usize;
        while config.max_slices.is_none_or(|limit| report.slices < limit) {
            report.slices += 1;
            match attempt.step(&self.durable_log, work) {
                Ok(Some(resolution)) => return Ok(Some(resolution)),
                Ok(None) => {}
                Err(error) => {
                    attempt.restart_scan();
                    return Err(error);
                }
            }
        }
        Ok(None)
    }

    pub(super) fn advance_directory_replay(
        &mut self,
        objects: &mut ObjectTable,
        config: TransactionPersistentGcConfig,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<()> {
        let mut replay = self
            .gc_directory_replay
            .take()
            .context("directory replay missing")?;
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("directory replay runtime missing")?
            .clone();
        runtime.ensure_quiescent_cleaner_admission()?;
        let work = config.slice_work.min(config.metadata_work).min(64) as usize;
        let result = (|| {
            while config.max_slices.is_none_or(|limit| report.slices < limit) {
                report.slices += 1;
                match replay.phase {
                    ReplayPhase::PriorDrain => {
                        if runtime.drain_rebased_directory_step(work)?.done {
                            replay.phase = ReplayPhase::Install;
                        }
                    }
                    ReplayPhase::Install => {
                        runtime.rebase_committed_persistent_winner_directory(
                            replay.index.clone(),
                            replay.allocation_frontier,
                            replay.directory_frontier,
                        )?;
                        replay.phase = ReplayPhase::Drain;
                    }
                    ReplayPhase::Drain => {
                        if runtime.drain_rebased_directory_step(work)?.done {
                            replay.phase = ReplayPhase::Slots;
                        }
                    }
                    ReplayPhase::Slots => {
                        if objects
                            .reconcile_directory_slots_step(&mut replay.slots, work, |object| {
                                Ok(!self.durable_gc_recovery_contains(object)?)
                            })?
                            .done
                        {
                            replay.phase = ReplayPhase::Records;
                        }
                    }
                    ReplayPhase::Records => {
                        if objects
                            .discard_obsolete_directory_records_step(&mut replay.records, work)?
                            .done
                        {
                            self.gc_maintenance_replay = false;
                            self.gc_directory_publication = None;
                            return Ok(true);
                        }
                    }
                }
            }
            Ok(false)
        })();
        match result {
            Ok(true) => Ok(()),
            Ok(false) => {
                self.gc_directory_replay = Some(replay);
                Ok(())
            }
            // A retry rediscovers authoritative state and first drains any
            // preceding rebase. The pending flag remains set on every error.
            Err(error) => {
                if let Some(attempt) = &mut self.gc_directory_publication {
                    attempt.restart_scan();
                }
                Err(error)
            }
        }
    }

    pub(super) fn advance_directory_gc(
        &mut self,
        objects: &mut ObjectTable,
        config: TransactionPersistentGcConfig,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<()> {
        let mut cycle = self
            .gc_directory
            .take()
            .context("directory maintenance state missing")?;
        report.epoch = cycle.epoch;
        report.marked_objects = cycle.marked;
        while config.max_slices.is_none_or(|limit| report.slices < limit) {
            let result = cycle.step(self, objects, config, report);
            report.slices += 1;
            if let Err(error) = result {
                // Resolve the retained attempted/previous head before deciding
                // whether runtime rebase is needed. Preparation alone has not
                // changed physical mappings and must preserve local versions.
                self.gc_maintenance_replay = true;
                return Err(error);
            }
            if matches!(cycle.phase, Phase::Complete) {
                self.gc_directory_publication = None;
                self.persistent_gc_state = None;
                self.shared_region_runtime
                    .as_ref()
                    .context("GC runtime missing")?
                    .set_durable_gc_pending(false)?;
                report.complete = true;
                return Ok(());
            }
        }
        self.gc_directory = Some(cycle);
        Ok(())
    }
}
