//! Cohort recovery from selected control authority.
//!
//! Selected ordinary suffixes, carried state and certificate successors join
//! before root-driven body materialization. Discharged abandoned endpoints and
//! superseded maintenance prefixes require opaque semantic authority.
//!
//! The persistence caller claims execution ownership and keeps every mapped
//! region stable throughout selection, metadata joins and installation. This
//! module performs no repair, rollback writes, policy installation or admission.

mod retirement_dependencies;
pub(crate) use retirement_dependencies::ProtectedUncoveredLps;

use super::control::{ControlSealCursor, semantic::ValidatedControlBundle};
use super::*;
use crate::runtime::transaction::persist::{GcPageReader, gc_control::ControlFloors};

/// Positional inputs: index is the actual mapped global region, including empty
/// slots. Layouts are immutable metadata, not object-body recovery results.
#[derive(Clone, Debug)]
pub(crate) struct ControlRegionRecoveryInput {
    pub(crate) type_layouts: TypeLayoutRegistry,
    pub(crate) options: RecoveryOptions,
}

/// All-version canonical joins and selected nonobject materialization must
/// succeed before constructing this result. Object bodies remain root-driven.
/// Keep the exact selected authority for the parent's atomic install/restore.
#[derive(Debug)]
pub(crate) struct ActivatedRecovery {
    recovered: RecoveredRegion,
    selected: Arc<ValidatedControlBundle>,
}

impl ActivatedRecovery {
    pub(crate) fn floors(&self) -> impl Iterator<Item = &ControlFloors> {
        self.selected.floors()
    }

    pub(crate) fn into_parts(self) -> (RecoveredRegion, Arc<ValidatedControlBundle>) {
        (self.recovered, self.selected)
    }
}

/// Production fixes publisher_region at zero. It is explicit here so isolated
/// fixtures can exercise actual nonzero global slots without renumbering them.
/// Scoped control serials never establish ordering between publisher regions.
/// Only an actual absence of a committed selected seal returns None.
fn select_bundle(
    reader: &GcPageReader,
    publisher_region: u32,
    inputs: &[ControlRegionRecoveryInput],
) -> Result<Option<Arc<ValidatedControlBundle>>> {
    let count = reader.region_count()?;
    ensure!(
        count > 0 && publisher_region < count,
        "control recovery publisher region is out of bounds"
    );
    ensure!(
        inputs.len() == usize::try_from(count)?,
        "control recovery inputs do not cover every mapped region"
    );
    // Inspect all other heads before reading a selected envelope. An unexpected
    // committed publisher is an authority conflict, never a candidate for a
    // guessed global maximum or permission to fall back to ordinary genesis.
    for region in 0..count {
        if region == publisher_region {
            continue;
        }
        reader.with_region_view(region, |view| {
            let mut seals = ControlSealCursor::default();
            while !seals.step(view, region, 256)? {}
            ensure!(
                seals.latest()?.is_none(),
                "committed GC control head in unexpected publisher region {region}"
            );
            Ok(())
        })?;
    }
    let Some(selected) = ValidatedControlBundle::read_selected(reader, publisher_region)? else {
        return Ok(None);
    };
    ensure!(
        selected.id().scope.region == publisher_region
            && selected.contract().regions.len() == inputs.len(),
        "selected control authority does not cover recovery cohort"
    );
    // read_selected validated the complete mapped scope list and physical
    // replay inventories. No second independent discovery can grant a start.
    Ok(Some(Arc::new(selected)))
}

/// One selected, quiescent metadata pass shared with subsequent GC capture.
/// No object body is read, and region slots are never renumbered or omitted.
#[derive(Debug)]
pub(crate) struct SelectedCopyMetadata {
    ordinary: Vec<BTreeMap<(u64, u32), copy_origins::OrdinaryCopyOrigin>>,
    carried: Vec<control::semantic::CarriedCopyWitness>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    moving: Vec<control::semantic::CarriedMovingWitness>,
    certificates: Vec<crate::runtime::transaction::persist::GcCopyCertificate>,
}

impl SelectedCopyMetadata {
    pub(crate) fn read(reader: &GcPageReader, bundle: &ValidatedControlBundle) -> Result<Self> {
        use committed_scan::{CommittedScanEvent, ScanStatus};
        use control::inventory::PhysicalStream;
        let mut result = Self {
            ordinary: Vec::with_capacity(reader.region_count()? as usize),
            carried: bundle.copies().copied().collect(),
            #[cfg(feature = "transaction-gc-offset-moving")]
            moving: bundle.moves().copied().collect(),
            certificates: Vec::new(),
        };
        let mut global = BTreeMap::new();
        for region in 0..reader.region_count()? {
            let origins = reader.with_region_view(region, |view| {
                let scope = bundle.contract().regions[region as usize];
                let inventory = bundle.inventory(scope)?;
                let empty = PhysicalStream::default();
                let mut origins = BTreeMap::new();
                for plan in bundle.replay_streams().filter(|p| p.scope() == scope) {
                    let application = closed_cuts::is_application_log_stream(plan.stream());
                    if !application && plan.stream() != crate::runtime::transaction::GC_RELOCATION_STREAM {
                        continue;
                    }
                    plan.validate_selected(bundle, view)?;
                    if plan.is_discharged() { continue; }
                    let index = inventory.streams.get(&plan.stream()).unwrap_or(&empty);
                    let mut cursor = plan.cursor(bundle, view)?;
                    if !application {
                        result.certificates.extend(certificates::capture_copy_certificates_from_cursor(
                            view, region, index, cursor,
                        )?);
                        continue;
                    }
                    loop {
                        let progress = cursor.step(view, index, 256, &mut |event| {
                            if let CommittedScanEvent::Entry { entry, position, publication } = event {
                                if entry.role()? != TxLogEntryRole::TObjectPub { return Ok(()); }
                                if let Ok((_, object)) = unpack_object_granule_id(entry.logical_id) {
                                    let raw = copy_origins::OrdinaryCopyOrigin { region, publication, position, entry };
                                    let key = (object, entry.version);
                                    if let Some(old) = global.insert(key, raw) {
                                        ensure!(old == raw, "distinct committed ordinary origins for object {object} version {}", entry.version);
                                    }
                                    if let Some(old) = origins.insert(key, raw) {
                                        ensure!(old == raw, "distinct committed ordinary origins for object {object} version {}", entry.version);
                                    }
                                }
                            }
                            Ok(())
                        })?;
                        match progress.status { ScanStatus::More => {}, ScanStatus::AwaitingCommit | ScanStatus::Exhausted => break }
                    }
                }
                Ok(origins)
            })?;
            result.ordinary.push(origins);
        }
        // Validate every observed certificate before reducing to current copies.
        // Scoped serials are ordered independently; exact duplicates remain
        // admissible and forks/changed origins cannot hide below a newer copy.
        let mut copies = result
            .carried
            .iter()
            .map(|w| *w.certificate())
            .chain(result.certificates.iter().copied())
            .collect::<Vec<_>>();
        copies.sort_by_key(|c| {
            (
                crate::runtime::transaction::persist::GcCopyScope::of(c.expected),
                c.serial,
            )
        });
        let mut index = crate::runtime::transaction::persist::GcCopyOriginIndex::new();
        for certificate in copies {
            if let Some(raw) = global.get(&(
                certificate.origin.initial.object,
                certificate.origin.initial.version,
            )) {
                ensure!(
                    raw.bind(certificate.origin.initial, certificate.kind)? == certificate.origin,
                    "GC certificate conflicts with retained ordinary origin"
                );
            }
            index.admit_committed(certificate)?;
        }
        Ok(result)
    }

    pub(crate) fn into_parts(
        self,
    ) -> (
        Vec<BTreeMap<(u64, u32), copy_origins::OrdinaryCopyOrigin>>,
        Vec<control::semantic::CarriedCopyWitness>,
        Vec<crate::runtime::transaction::persist::GcCopyCertificate>,
    ) {
        (self.ordinary, self.carried, self.certificates)
    }

    fn candidates(&self) -> Result<Vec<Vec<relocations::ObjectCandidate>>> {
        use relocations::ObjectCandidate;
        let mut current = BTreeMap::new();
        for raw in self.ordinary.iter().flat_map(|part| part.values()) {
            let candidate = ObjectCandidate::from_ordinary(*raw, None)?;
            current.insert(candidate.key()?, candidate);
        }
        for witness in &self.carried {
            let candidate = ObjectCandidate::from_carried(*witness)?;
            let key = candidate.key()?;
            if let Some(old) = current.get(&key) {
                let joined = *old.join(&candidate)?;
                current.insert(key, joined);
            } else {
                current.insert(key, candidate);
            }
        }
        #[cfg(feature = "transaction-gc-offset-moving")]
        for witness in &self.moving {
            let candidate = ObjectCandidate::from_moving(*witness)?;
            let key = candidate.key()?;
            let candidate = if let Some(old) = current.get(&key) {
                *old.join(&candidate)?
            } else {
                candidate
            };
            current.insert(key, candidate);
        }
        let mut certificates = self.certificates.clone();
        certificates.sort_by_key(|c| {
            (
                crate::runtime::transaction::persist::GcCopyScope::of(c.expected),
                c.serial,
            )
        });
        for certificate in certificates {
            let key = (
                certificate.origin.initial.object,
                certificate.origin.initial.version,
            );
            let previous = *current.get(&key).context(
                "GC certificate has neither retained ordinary nor selected carried origin",
            )?;
            let next = match previous.certificate() {
                Some(old) if old.serial > certificate.serial => previous,
                Some(_) => previous.with_committed_successor(certificate)?,
                None => ObjectCandidate::from_ordinary(
                    *previous.ordinary_origin().unwrap(),
                    Some(certificate),
                )?,
            };
            current.insert(key, next);
        }
        let mut regions = vec![Vec::new(); self.ordinary.len()];
        for candidate in current.into_values() {
            regions
                .get_mut(candidate.region() as usize)
                .context("object candidate region outside selected cohort")?
                .push(candidate);
        }
        Ok(regions)
    }
}

/// Recover one complete, stable cohort. None means no selected seal; a bad
/// selected bundle or any selected join/body is an error, never genesis replay.
pub(crate) fn recover_selected(
    reader: &GcPageReader,
    publisher_region: u32,
    inputs: &[ControlRegionRecoveryInput],
) -> Result<Option<ActivatedRecovery>> {
    let Some(selected) = select_bundle(reader, publisher_region, inputs)? else {
        return Ok(None);
    };
    let copies = SelectedCopyMetadata::read(reader, &selected)?;
    let candidates = copies.candidates()?;
    let mut region_inputs = Vec::with_capacity(inputs.len());
    let mut undo_metadata = UndoMetadata::default();
    for (region, candidates) in candidates.into_iter().enumerate() {
        let region = u32::try_from(region)?;
        region_inputs.push(reader.with_region_view(region, |view| {
            let scope = selected.contract().regions[region as usize];
            let inventory = selected.inventory(scope)?;
            let streams = discover_streams(view)?;
            let mut nonobjects = nonobject_metadata::NonobjectMetadata::new();
            nonobjects.scan_region(view, region, inventory, Some(&selected))?;
            // Include carried roots/size exactly once in the cohort join.
            if region == publisher_region {
                nonobjects.include_carried(&selected)?;
            }
            let mut frontier = BTreeMap::new();
            let mut gc_records = Vec::new();
            let mut winners = resident_winners::ResidentWinnerBuilder::new();
            let empty = control::inventory::PhysicalStream::default();
            for plan in selected.replay_streams().filter(|p| {
                p.scope() == scope && closed_cuts::is_application_log_stream(p.stream())
            }) {
                let baseline = plan.baseline_application_commits();
                if baseline != 0 {
                    frontier.insert(plan.stream(), baseline);
                }
                plan.validate_selected(&selected, view)?;
                if plan.is_discharged() {
                    continue;
                }
                let index = inventory.streams.get(&plan.stream()).unwrap_or(&empty);
                let mut cursor = plan.cursor(&selected, view)?;
                let mut application = false;
                loop {
                    let progress = cursor.step(view, index, 256, &mut |event| {
                        use committed_scan::CommittedScanEvent;
                        match event {
                            CommittedScanEvent::Begin { .. } => application = false,
                            CommittedScanEvent::Entry { entry, .. } => {
                                application = entry.role()? != TxLogEntryRole::Gc;
                                match entry.role()? {
                                    TxLogEntryRole::TMemoryUndo => {
                                        undo_metadata.note_committed(region, entry);
                                    }
                                    TxLogEntryRole::RedoImage => {
                                        undo_metadata.note_redo_committed(region, entry);
                                    }
                                    TxLogEntryRole::TObjectPub => {
                                        // Root/size/object bodies are selected by their typed
                                        // global reducers, never by this physical inventory.
                                        #[cfg(test)]
                                        crate::runtime::transaction::recovery_measurement::native(|n, valid| crate::runtime::transaction::recovery_measurement::increment(&mut n.publication_reduction_visits, valid));
                                        winners.push(RecoveryWinner {
                                            logical_id: entry.logical_id,
                                            version: entry.version,
                                            data_block: entry.data_block,
                                            data_offset: entry.data_offset,
                                        })?;
                                    }
                                    TxLogEntryRole::Gc => {
                                        ensure!(
                                            validate_entry_data_block(view, entry)?,
                                            "committed GC data generation or block kind mismatch"
                                        );
                                        with_validated_publication_payload(
                                            view,
                                            &DataChunkIndex,
                                            entry,
                                            &mut |header, _, payload| {
                                                gc_records.push(RecoveredGcRecord::decode(
                                                    header,
                                                    payload,
                                                    plan.stream(),
                                                    entry,
                                                )?);
                                                Ok(())
                                            },
                                        )?;
                                    }
                                }
                            }
                            CommittedScanEvent::Commit { .. } => {
                                if application {
                                    let n = frontier.entry(plan.stream()).or_insert(0u64);
                                    *n = n
                                        .checked_add(1)
                                        .context("selected application count overflow")?;
                                    #[cfg(test)]
                                    crate::runtime::transaction::recovery_measurement::native(|n, valid| crate::runtime::transaction::recovery_measurement::increment(&mut n.selected_application_commit_visits, valid));
                                }
                            }
                        }
                        Ok(())
                    })?;
                    match progress.status {
                        committed_scan::ScanStatus::More => {}
                        committed_scan::ScanStatus::Exhausted
                        | committed_scan::ScanStatus::AwaitingCommit => break,
                    }
                }
                // Separate raw classification grants no ordinary publication
                // authority. It shares the exact selected start and strict reader.
                plan.cursor(&selected, view)?.classify_transactions(
                    view,
                    index,
                    &mut |transaction| {
                        if transaction.final_lp.is_none() {
                            for (entry, _) in transaction.entries {
                                match entry.role()? {
                                    TxLogEntryRole::TMemoryUndo => {
                                        undo_metadata.note_pending(region, entry)
                                    }
                                    TxLogEntryRole::RedoImage => undo_metadata.note_redo_pending(entry),
                                    _ => {}
                                }
                            }
                        }
                        Ok(())
                    },
                )?;
            }
            let floor = selected
                .floors()
                .find(|f| f.scope == scope)
                .context("selected scope has no floors")?;
            let next_stream_id = inventory
                .streams
                .keys()
                .copied()
                .filter(|s| closed_cuts::is_application_log_stream(*s))
                .try_fold(floor.next_stream_id, |next, stream| {
                    Ok::<_, crate::Error>(
                        next.max(
                            stream
                                .checked_add(1)
                                .context("selected stream namespace exhausted")?,
                        ),
                    )
                })?;
            let mut nonobject_sources = BTreeMap::new();
            nonobject_sources.insert(region, MappedGcReadBackend::from_view(view)?);
            let mapped_source = view
                .mapped_region_source()
                .context("selected recovery requires mapped regions")?;
            let recovered = RecoveredRegion {
                selected_control: Some(selected.clone()),
                undo_metadata: UndoMetadata::default(),
                application_frontier: frontier,
                forgotten_application_commits: floor.forgotten_application_commits,
                gc_records,
                gc_manifest: recover_selected_manifest(reader, &selected, scope)?,
                streams,
                winners: winners.finish()?,
                object_metadata: object_metadata::RecoveredObjectMetadata::from_region(
                    view, region, candidates,
                )?,
                nonobject_metadata: nonobjects,
                nonobject_sources,
                tmemory_size_winners: Vec::new(),
                type_layouts: inputs[region as usize].type_layouts.clone(),
                root_object_ids: Vec::new(),
                root_winners: Vec::new(),
                tmemory_undo_rollbacks: Vec::new(),
                next_stream_id,
                control_object_allocation_floor: floor.next_object_id,
                mapped_region_source: Some(mapped_source.clone()),
                #[cfg(test)]
                recovery_worker_nodes_for_test: Vec::new(),
            };
            Ok(RecoveredRegionInput {
                recovered,
                mapped_source,
                mapped_len: view
                    .num_blocks()
                    .checked_mul(view.block_size())
                    .context("selected mapped length overflow")?,
            })
        })?);
    }
    // One global metadata join precedes every required undo body read.
    region_inputs[0].recovered.undo_metadata = undo_metadata;
    let recovered = RecoveredRegion::merge_region_set(region_inputs)?;
    // merge_region_set joins every canonical object/nonobject version before
    // selected roots are materialized. Reachable objects remain a parent stage.
    recovered.committed_object_floors()?;
    Ok(Some(ActivatedRecovery {
        recovered,
        selected,
    }))
}

fn recover_selected_manifest(
    reader: &GcPageReader,
    bundle: &ValidatedControlBundle,
    scope: crate::runtime::transaction::persist::gc_control::ControlScope,
) -> Result<Option<GcPageRef>> {
    recover_selected_manifest_requiring(reader, bundle, scope, None)
}
pub(super) fn recover_selected_manifest_requiring(
    reader: &GcPageReader,
    bundle: &ValidatedControlBundle,
    scope: crate::runtime::transaction::persist::gc_control::ControlScope,
    required: Option<GcPageRef>,
) -> Result<Option<GcPageRef>> {
    use crate::runtime::transaction::persist::gc_control::MaintenanceReplacement;
    use crate::runtime::transaction::{
        GcManifestScanCursor, PAGED_GC_STREAM, read_gc_record_in_view, scan_gc_manifests_in_view,
    };
    let Some(plan) = bundle.replay_stream(scope, PAGED_GC_STREAM)? else {
        return Ok(None);
    };
    reader.with_region_view(scope.region, |view| {
        plan.validate_selected(bundle, view)?;
        let inventory = bundle.inventory(scope)?;
        let empty = control::inventory::PhysicalStream::default();
        let index = inventory.streams.get(&PAGED_GC_STREAM).unwrap_or(&empty);
        let prefix = plan.maintenance_start(bundle, view)?;
        let cursor = match prefix {
            Some(prefix) => committed_scan::CommittedStreamCursor::from_certified_prefix(
                view,
                scope.region,
                index,
                &prefix,
            )?,
            None => committed_scan::CommittedStreamCursor::new(
                view.storage_incarnation()?,
                PAGED_GC_STREAM,
            ),
        };
        let through_epoch = bundle
            .pgc_supersession(scope)?
            .map(|prefix| match prefix.replacement {
                MaintenanceReplacement::Pgc { through_epoch } => Ok(through_epoch),
                _ => bail!("selected PGC prefix has another maintenance replacement"),
            })
            .transpose()?;
        let mut latest = None;
        let mut required_seen = required.is_none();
        let mut cursor = cursor.require_complete_transactions();
        loop {
            let progress = cursor.step(view, index, 256, &mut |event| {
                if let committed_scan::CommittedScanEvent::Entry {
                    entry,
                    position,
                    publication,
                } = event
                {
                    ensure!(
                        entry.role()? == TxLogEntryRole::Gc
                            && is_final_lp(entry)
                            && publication.ordinal == 0,
                        "paged GC stream contains a mixed or provisional log entry"
                    );
                    if let Some(epoch) = through_epoch {
                        ensure!(
                            entry.logical_id > epoch,
                            "PGC publication appears after its superseded epoch endpoint"
                        );
                    }
                    // Address exactly this authenticated suffix LP. The existing
                    // framing scanner reads no covered old manifest pointer.
                    let mut scan = GcManifestScanCursor {
                        region: scope.region,
                        block: position.block,
                        entry: position.entry,
                        done: false,
                    };
                    let scanned = scan_gc_manifests_in_view(
                        view,
                        view.storage_incarnation()?,
                        scope.region,
                        &mut scan,
                        1,
                    )?;
                    ensure!(
                        scanned.candidates.len() == 1,
                        "selected PGC suffix manifest was not observed"
                    );
                    if required == Some(scanned.candidates[0].reference) {
                        required_seen = true;
                    }
                    manifests::select_latest_ref(&mut latest, scanned.candidates[0].reference)?;
                }
                Ok(())
            })?;
            match progress.status {
                committed_scan::ScanStatus::More => {}
                committed_scan::ScanStatus::Exhausted => break,
                committed_scan::ScanStatus::AwaitingCommit => {
                    bail!("paged GC stream has an unresolved suffix transaction")
                }
            }
        }
        ensure!(
            required_seen,
            "trace anchor has no actual acknowledged PGC LP in selected suffix"
        );
        if let Some(reference) = latest {
            let bytes = read_gc_record_in_view(view, view.storage_incarnation()?, reference)?;
            ensure!(
                u32::from_le_bytes(bytes[bytes.len() - 4..].try_into().unwrap())
                    == reference.checksum,
                "selected GC manifest checksum identity mismatch"
            );
            let mut entry = TxLogEntry::new(
                reference.epoch,
                reference.txid,
                (reference.txid << 1) | 1,
                reference.block,
                reference.offset,
            );
            entry.set_role(TxLogEntryRole::Gc);
            entry.set_data_block_generation(reference.generation)?;
            entry.seal_crc32();
            let record = RecoveredGcRecord::decode_record(&bytes, PAGED_GC_STREAM, entry)?;
            ensure!(
                record.epoch == reference.epoch
                    && record.sequence == reference.sequence
                    && record.payload.starts_with(b"GCM1"),
                "selected GC manifest identity or envelope mismatch"
            );
        }
        Ok(latest)
    })
}
