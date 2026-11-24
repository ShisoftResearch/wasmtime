//! Scan-derived retained object views. Cuts contain stream boundaries, never an
//! ObjectId/address map. The caller retains the selected C authority, ordinary
//! publication proof, layouts and selected bodies until replacement authority
//! commits. None of these metadata observations grants retirement permission.

use super::closed_cuts::{ClosedLogPosition, is_application_log_stream};
use super::committed_scan::{CommittedScanEvent, ScanStatus};
use super::control::inventory::{PhysicalInventory, PhysicalStream};
use super::control::semantic::ValidatedControlBundle;
use super::relocations::ObjectCandidate;
use super::*;
use crate::runtime::transaction::persist::{
    GcPageReader,
    gc_control::{ControlBatchId, ControlScope},
};

const MAGIC: &[u8; 8] = b"RTVIEW01";

mod encoding;
pub(crate) use encoding::RetainedCutEncodingCursor;

mod stream;
pub(crate) use stream::{RetainedStreamCursor, RetainedStreamMetadata};

mod snapshot;
pub(crate) use snapshot::{
    CapturedRetainedSnapshot, FinalSnapshotMetadata, RetainedSnapshotCursor,
};

mod layouts;
pub(crate) use layouts::RetainedLayoutInputsCursor;

#[derive(Clone, Debug, Eq, PartialEq)]
struct Baseline {
    id: ControlBatchId,
    digest: [u8; 32],
}

/// A cut of committed application transactions relative to selected control C
/// (or genesis). None means no suffix transaction at E, not a fabricated LP.
/// Parent capture must exclude writers and keep all mapped regions stable.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RetainedObjectCut {
    regions: Vec<ControlScope>,
    baseline: Option<Baseline>,
    streams: BTreeMap<(u32, u32), Option<ClosedLogPosition>>,
}

impl RetainedObjectCut {
    #[cfg(test)]
    pub(crate) fn capture(recovered: &RecoveredRegion, reader: &GcPageReader) -> Result<Self> {
        scan_cut(recovered, reader, None, false).map(|(cut, _)| cut)
    }

    /// Capture the current cut inside a fresh, exclusive recovery callback.
    /// Only this call can use the just-scanned suffix observations.
    pub(crate) fn capture_current_snapshot(
        recovered: &RecoveredRegion,
        reader: &GcPageReader,
    ) -> Result<Self> {
        scan_cut(recovered, reader, None, true).map(|(cut, _)| cut)
    }

    /// Revalidate exact C/cohort and find each saved suffix boundary in actual
    /// committed replay. Later commits/new streams are allowed, missing proof
    /// is not. No object body or superseded historical body is inspected.
    pub(crate) fn validate(
        &self,
        recovered: &RecoveredRegion,
        reader: &GcPageReader,
    ) -> Result<()> {
        self.check_structure()?;
        #[cfg(feature = "transaction-gc-offset-moving")]
        if let Some(selected) = ValidatedControlBundle::read_selected(reader, 0)? {
            if let Some(witness) = selected.trace_rebind() {
                if witness.payload().matches_cut(self)? {
                    ensure!(
                        recovered.selected_control.as_ref().map(|c| c.envelope())
                            == Some(selected.envelope())
                            && self.regions == selected.contract().regions,
                        "retained E rebind differs from actual selected cohort"
                    );
                    // read_selected minted this exact epoch/context/inventory witness
                    // after validating its acknowledged PGC anchor and full closure.
                    return Ok(());
                }
            }
        }
        let (current, found) = scan_cut(recovered, reader, Some(self), false)?;
        ensure!(
            self.regions == current.regions,
            "retained cut cohort changed"
        );
        ensure!(
            self.baseline == current.baseline,
            "retained cut baseline control changed"
        );
        for (key, boundary) in &self.streams {
            ensure!(
                current.streams.contains_key(key),
                "retained cut stream disappeared"
            );
            if boundary.is_some() {
                ensure!(
                    found.contains(key),
                    "retained cut lost committed suffix boundary"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        self.check_structure()?;
        let mut bytes = MAGIC.to_vec();
        put32(&mut bytes, u32::try_from(self.regions.len())?);
        put32(&mut bytes, u32::try_from(self.streams.len())?);
        bytes.push(u8::from(self.baseline.is_some()));
        bytes.extend_from_slice(&[0; 7]);
        if let Some(base) = &self.baseline {
            put_scope(&mut bytes, base.id.scope);
            bytes.extend_from_slice(&base.id.serial.to_le_bytes());
            bytes.extend_from_slice(&base.id.nonce.to_le_bytes());
            bytes.extend_from_slice(&base.digest);
        }
        for scope in &self.regions {
            put_scope(&mut bytes, *scope);
        }
        for (&(region, stream), boundary) in &self.streams {
            put32(&mut bytes, region);
            put32(&mut bytes, stream);
            bytes.push(u8::from(boundary.is_some()));
            bytes.extend_from_slice(&[0; 3]);
            if let Some(boundary) = boundary {
                bytes.extend_from_slice(&boundary.encode());
            }
        }
        let checksum = crc32fast::hash(&bytes);
        bytes.extend_from_slice(&checksum.to_le_bytes());
        Ok(bytes)
    }

    /// Structural decode only, so completed F recovery need not reopen retired
    /// E evidence. Unfinished recovery must separately call validate.
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() >= 28, "retained cut truncated");
        let end = bytes.len() - 4;
        ensure!(
            crc32fast::hash(&bytes[..end]) == u32::from_le_bytes(bytes[end..].try_into().unwrap()),
            "retained cut checksum mismatch"
        );
        let mut input = Input(&bytes[..end]);
        ensure!(input.take(8)? == MAGIC, "unsupported retained cut format");
        let regions = input.u32()? as usize;
        let streams = input.u32()? as usize;
        let has_base = input.flag()?;
        ensure!(input.take(7)? == [0; 7], "retained cut reserved bytes");
        // Check count-directed allocation against actual framing, not a cap.
        let minimum = regions
            .checked_mul(20)
            .and_then(|n| streams.checked_mul(12).and_then(|m| n.checked_add(m)))
            .context("retained cut count overflow")?;
        ensure!(
            minimum <= input.0.len(),
            "retained cut counts exceed framing"
        );
        let baseline = if has_base {
            Some(Baseline {
                id: ControlBatchId {
                    scope: input.scope()?,
                    serial: input.u64()?,
                    nonce: input.u64()?,
                },
                digest: input.take(32)?.try_into().unwrap(),
            })
        } else {
            None
        };
        let mut scopes = Vec::new();
        for _ in 0..regions {
            scopes.push(input.scope()?);
        }
        let mut cuts = BTreeMap::new();
        let mut previous = None;
        for _ in 0..streams {
            let key = (input.u32()?, input.u32()?);
            let has_cut = input.flag()?;
            ensure!(input.take(3)? == [0; 3], "retained stream reserved bytes");
            let boundary = if has_cut {
                Some(ClosedLogPosition::decode(input.take(64)?)?)
            } else {
                None
            };
            ensure!(
                previous.is_none_or(|old| old < key),
                "retained streams not strictly ordered"
            );
            cuts.insert(key, boundary);
            previous = Some(key);
        }
        ensure!(input.0.is_empty(), "retained cut trailing bytes");
        let cut = Self {
            regions: scopes,
            baseline,
            streams: cuts,
        };
        cut.check_structure()?;
        Ok(cut)
    }

    fn check_structure(&self) -> Result<()> {
        ensure!(!self.regions.is_empty(), "retained cut empty cohort");
        let mut incarnations = BTreeSet::new();
        for (index, scope) in self.regions.iter().enumerate() {
            ensure!(
                scope.region as usize == index
                    && (scope.incarnation_high != 0 || scope.incarnation_low != 0),
                "retained cut invalid scope"
            );
            ensure!(
                incarnations.insert((scope.incarnation_high, scope.incarnation_low)),
                "retained cut duplicate backing incarnation"
            );
        }
        if let Some(base) = &self.baseline {
            ensure!(
                base.id.serial > 0
                    && base.id.nonce > 0
                    && base.id.scope.region == 0
                    && self.regions.first() == Some(&base.id.scope),
                "retained cut invalid baseline identity"
            );
        }
        for (&(region, stream), boundary) in &self.streams {
            let scope = self
                .regions
                .get(region as usize)
                .context("retained stream outside cohort")?;
            ensure!(
                is_application_log_stream(stream),
                "retained cut names maintenance stream"
            );
            if let Some(cut) = boundary {
                ensure!(
                    cut.region == region
                        && cut.stream == stream
                        && cut.incarnation_high == scope.incarnation_high
                        && cut.incarnation_low == scope.incarnation_low
                        && cut.next_entry > 0
                        && cut.final_txid <= u32::MAX >> 1,
                    "retained boundary scope mismatch"
                );
            }
        }
        Ok(())
    }

    fn covers(&self, candidate: &ObjectCandidate) -> Result<bool> {
        #[cfg(feature = "transaction-gc-offset-moving")]
        if let Some(witness) = candidate.moving_witness() {
            ensure!(
                self.baseline
                    .as_ref()
                    .is_some_and(|b| b.id == witness.batch()),
                "moving retained candidate has another baseline"
            );
            return Ok(true);
        }

        if let Some(witness) = candidate.carried_witness() {
            ensure!(
                self.baseline
                    .as_ref()
                    .is_some_and(|base| base.id == witness.batch()),
                "retained candidate has another carried baseline"
            );
            return Ok(true);
        }
        let origin = candidate
            .ordinary_origin()
            .context("retained candidate lacks publication evidence")?;
        let lp = origin.publication.final_lp;
        let Some(Some(cut)) = self.streams.get(&(origin.region, lp.stream)) else {
            return Ok(false);
        };
        // Classify the FINAL LP, never an earlier entry of the transaction.
        cut.covers_entry(lp, origin.region)
    }
}

fn put32(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes());
}
fn put_scope(bytes: &mut Vec<u8>, scope: ControlScope) {
    bytes.extend_from_slice(&scope.incarnation_high.to_le_bytes());
    bytes.extend_from_slice(&scope.incarnation_low.to_le_bytes());
    put32(bytes, scope.region);
}
struct Input<'a>(&'a [u8]);
impl<'a> Input<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        ensure!(len <= self.0.len(), "retained cut truncated field");
        let (part, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(part)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn flag(&mut self) -> Result<bool> {
        match self.take(1)?[0] {
            0 => Ok(false),
            1 => Ok(true),
            _ => bail!("retained cut invalid tag"),
        }
    }
    fn scope(&mut self) -> Result<ControlScope> {
        Ok(ControlScope {
            incarnation_high: self.u64()?,
            incarnation_low: self.u64()?,
            region: self.u32()?,
        })
    }
}

fn scan_cut(
    recovered: &RecoveredRegion,
    reader: &GcPageReader,
    required: Option<&RetainedObjectCut>,
    use_fresh_observations: bool,
) -> Result<(RetainedObjectCut, BTreeSet<(u32, u32)>)> {
    let count = reader.region_count()?;
    ensure!(
        count as usize == recovered.object_metadata.regions.len() && count > 0,
        "retained recovery cohort size mismatch"
    );
    let selected = ValidatedControlBundle::read_selected(reader, 0)?;
    ensure!(
        recovered.selected_control.as_ref().map(|c| c.envelope())
            == selected.as_ref().map(|c| c.envelope()),
        "retained recovered control differs from mapped authority"
    );
    let mut scopes = Vec::new();
    let mut streams = BTreeMap::new();
    let mut found = BTreeSet::new();
    let baseline = selected.as_ref().map(|c| Baseline {
        id: c.id(),
        digest: c.envelope().digest,
    });
    for region in 0..count {
        reader.with_region_view(region, |view| {
            let inc = view.storage_incarnation()?;
            let scope = ControlScope {
                incarnation_high: inc.high,
                incarnation_low: inc.low,
                region,
            };
            let metadata = &recovered.object_metadata.regions[region as usize];
            ensure!(metadata.index == region, "retained region slot changed");
            let old = metadata
                .reader
                .as_ref()
                .context("retained view requires mapped recovery metadata")?;
            ensure!(
                BlockRegionBackendView::new(old).storage_incarnation()? == inc,
                "retained recovery backing differs from reader"
            );
            scopes.push(scope);
            let mut seals = control::ControlSealCursor::default();
            while !seals.step(view, region, 256)? {}
            if region != 0 {
                ensure!(
                    seals.latest()?.is_none(),
                    "retained control publisher outside region zero"
                );
            }
            let physical = PhysicalInventory::scan(view, region)?;
            let empty = PhysicalStream::default();
            let names = if let Some(selected) = &selected {
                ensure!(
                    selected.contract().regions.get(region as usize) == Some(&scope),
                    "retained control cohort mismatch"
                );
                selected.validate_inventory(view, &physical)?;
                selected
                    .replay_streams()
                    .filter(|p| p.scope() == scope && is_application_log_stream(p.stream()))
                    .map(|p| p.stream())
                    .collect::<Vec<_>>()
            } else {
                physical
                    .streams
                    .keys()
                    .copied()
                    .filter(|s| is_application_log_stream(*s))
                    .collect()
            };
            for stream in names {
                let key = (region, stream);
                let index = physical.streams.get(&stream).unwrap_or(&empty);
                let mut scan = if let Some(selected) = &selected {
                    let plan = selected
                        .replay_stream(scope, stream)?
                        .context("retained selected stream missing")?;
                    plan.validate_selected(selected, view)?;
                    if plan.is_discharged() {
                        streams.insert(key, None);
                        continue;
                    }
                    plan.cursor(selected, view)?
                } else {
                    ensure!(
                        index.logs.first().is_none_or(|log| log.sequence == 0),
                        "retained genesis lost log prefix"
                    );
                    committed_scan::CommittedStreamCursor::new(inc, stream)
                };
                if use_fresh_observations
                    && let Some(last) = recovered.nonobject_metadata.observed_suffix(
                        scope,
                        selected.as_ref(),
                        stream,
                    )
                {
                    streams.insert(key, last);
                    continue;
                }
                let mut last = None;
                loop {
                    let progress = scan.step(view, index, 256, &mut |event| {
                        if let CommittedScanEvent::Commit { txid, after } = event {
                            let cut = ClosedLogPosition {
                                incarnation_high: inc.high,
                                incarnation_low: inc.low,
                                region,
                                stream,
                                log_block: after.block,
                                log_generation: after.generation,
                                block_sequence: after.sequence,
                                next_entry: after.entry,
                                final_txid: txid,
                            };
                            if required
                                .and_then(|r| r.streams.get(&key))
                                .and_then(Option::as_ref)
                                == Some(&cut)
                            {
                                found.insert(key);
                            }
                            last = Some(cut);
                        }
                        Ok(())
                    })?;
                    match progress.status {
                        ScanStatus::More => {}
                        ScanStatus::Exhausted | ScanStatus::AwaitingCommit => break,
                    }
                }
                streams.insert(key, last);
            }
            Ok(())
        })?;
    }
    let cut = RetainedObjectCut {
        regions: scopes,
        baseline,
        streams,
    };
    cut.check_structure()?;
    Ok((cut, found))
}

/// Owned selected metadata/readers; versions and contains perform no body I/O.
/// A missing/corrupt selected body fails materialize, never selects an older one.
#[derive(Debug)]
pub(crate) struct RetainedObjectInventory {
    entries: BTreeMap<u64, (usize, ObjectCandidate)>,
    versions: BTreeMap<u64, u32>,
    regions: Vec<(usize, Option<MappedGcReadBackend>)>,
    source: Option<Arc<dyn MappedRegionSource>>,
}

/// Logical metadata occupancy, not allocated BTree node bytes or mapped RAM.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct RetainedInventoryUsage {
    pub(crate) object_entries: usize,
    pub(crate) version_entries: usize,
    pub(crate) region_slots: usize,
    /// Includes this inventory's inline storage and occupied key/value/region
    /// payloads. Excludes BTree nodes/slack, Vec spare capacity, Arc targets,
    /// mapped bytes, allocator overhead and other owners of shared metadata.
    pub(crate) inline_bytes_lower_bound: usize,
}

impl RetainedObjectInventory {
    /// No allocation, body read, certificate validation or mapping traversal.
    pub(crate) fn metadata_usage(&self) -> RetainedInventoryUsage {
        RetainedInventoryUsage {
            object_entries: self.entries.len(),
            version_entries: self.versions.len(),
            region_slots: self.regions.len(),
            inline_bytes_lower_bound: core::mem::size_of::<Self>()
                + self.entries.len()
                    * (core::mem::size_of::<u64>()
                        + core::mem::size_of::<(usize, ObjectCandidate)>())
                + self.versions.len() * (core::mem::size_of::<u64>() + core::mem::size_of::<u32>())
                + self.regions.len() * core::mem::size_of::<(usize, Option<MappedGcReadBackend>)>(),
        }
    }

    pub(crate) fn versions(&self) -> &BTreeMap<u64, u32> {
        &self.versions
    }
    pub(crate) fn contains(&self, id: u64) -> bool {
        self.entries.contains_key(&id)
    }
    #[cfg(test)]
    pub(crate) fn mapped_source(&self) -> Result<Arc<dyn MappedRegionSource>> {
        self.source
            .clone()
            .context("retained inventory has no mapped source")
    }
    /// Metadata-only handle; call describe and finish incremental validation
    /// under retained admission before exposing this source's graph edges.
    pub(crate) fn source(&self, id: u64) -> Result<RetainedObjectSource> {
        let (region, candidate) = self
            .entries
            .get(&id)
            .context("retained source missing from inventory")?;
        let (base, reader) = &self.regions[*region];
        Ok(RetainedObjectSource {
            candidate: *candidate,
            reader: reader.clone().context("retained source has no mapping")?,
            byte_base: *base,
            description: None,
        })
    }

    pub(crate) fn materialize(&self, id: u64) -> Result<RecoveredObjectWinner> {
        let (region, candidate) = self
            .entries
            .get(&id)
            .context("retained object missing from selected inventory")?;
        let (base, reader) = &self.regions[*region];
        let view = BlockRegionBackendView::new(
            reader
                .as_ref()
                .context("retained object has no mapped reader")?,
        );
        let mut winner = candidate.validate_materialize(&view)?;
        adjust_block_id(
            &mut winner.data_block,
            u32::try_from(*base / BLOCK_SIZE)?,
            "retained composite block overflow",
        )?;
        winner.data_record_offset = winner
            .data_record_offset
            .checked_add(*base)
            .context("retained composite offset overflow")?;
        Ok(winner)
    }
}

/// Unadmitted source. Describing it reads exactly 56 body/header bytes plus
/// fixed native metadata. No whole-object materialization or span walk occurs.
#[derive(Clone, Debug)]
pub(crate) struct RetainedObjectSource {
    candidate: ObjectCandidate,
    reader: MappedGcReadBackend,
    byte_base: usize,
    description: Option<RetainedSourceDescriptor>,
}
#[derive(Clone, Debug)]
pub(crate) struct RetainedSourceDescriptor {
    pub(crate) winner: RecoveredObjectWinner,
    pub(crate) certificate: Option<crate::runtime::transaction::persist::GcCopyCertificate>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    moving_reference: Option<crate::runtime::transaction::persist::GcObjectRecordRef>,
    pub(crate) first_block: u32,
    pub(crate) last_block: u32,
    pub(crate) chunk_blocks: u32,
    chunk_start: u32,
    generation: u32,
}
impl RetainedSourceDescriptor {
    pub(crate) fn validation_reference(
        &self,
    ) -> Option<crate::runtime::transaction::persist::GcObjectRecordRef> {
        #[cfg(feature = "transaction-gc-offset-moving")]
        if let Some(reference) = self.moving_reference {
            return Some(reference);
        }
        self.certificate.map(|c| c.replacement)
    }
}
impl RetainedObjectSource {
    pub(crate) fn with_region_view<T>(
        &self,
        visit: impl FnOnce(&BlockRegionBackendView<'_>) -> Result<T>,
    ) -> Result<T> {
        visit(&BlockRegionBackendView::new(&self.reader))
    }
    pub(crate) fn describe(&mut self) -> Result<RetainedSourceDescriptor> {
        if let Some(description) = &self.description {
            return Ok(description.clone());
        }
        let description = self.with_region_view(|view| {
            let (mut winner, chunk_start, chunk_blocks) = self.candidate.retained_header(view)?;
            let first_block = winner.data_block;
            let end = winner
                .data_record_offset
                .checked_add(24)
                .and_then(|n| n.checked_add(usize::try_from(winner.record_len).ok()?))
                .context("retained descriptor end overflow")?;
            // Winner length remains application-body bytes. Physical retained
            // validation includes the adjacent immutable aux frame and cell.
            let end = if SELECTED_IS_OFFSET {
                end.checked_add(
                    crate::runtime::transaction::persist::direct_chain_format::AUX_ALLOCATION_BYTES,
                )
                .context("retained bundle descriptor end overflow")?
            } else {
                end
            };
            let last_block = u32::try_from((end - 1) / view.block_size())?;
            let generation = view.block_meta(first_block)?.generation;
            adjust_block_id(
                &mut winner.data_block,
                u32::try_from(self.byte_base / BLOCK_SIZE)?,
                "retained composite block overflow",
            )?;
            winner.data_record_offset = winner
                .data_record_offset
                .checked_add(self.byte_base)
                .context("retained composite offset overflow")?;
            Ok(RetainedSourceDescriptor {
                winner,
                certificate: self.candidate.certificate().copied(),
                #[cfg(feature = "transaction-gc-offset-moving")]
                moving_reference: self
                    .candidate
                    .moving_witness()
                    .map(|w| w.record().replacement),
                first_block,
                last_block,
                chunk_blocks,
                chunk_start,
                generation,
            })
        })?;
        self.description = Some(description.clone());
        Ok(description)
    }
    /// Check exactly one block in the selected immutable span. Caller charges
    /// one preparation work unit and resumes with the next block on success.
    pub(crate) fn validate_block(&self, block: u32) -> Result<()> {
        let source = self
            .description
            .as_ref()
            .context("retained source not described")?;
        ensure!(
            block >= source.first_block && block <= source.last_block,
            "retained validation block out of range"
        );
        self.with_region_view(|view| {
            let meta = view.block_meta(block)?;
            ensure!(
                meta.is_active_or_sealed()?
                    && meta.kind()? == BlockKind::ObjectData
                    && meta.chunk_start == source.chunk_start
                    && meta.generation == source.generation
                    && meta.chunk_blocks == source.chunk_blocks,
                "retained source span missing or reused"
            );
            Ok(())
        })
    }
}

pub(crate) fn inventory_at(
    recovered: &RecoveredRegion,
    cut: &RetainedObjectCut,
) -> Result<RetainedObjectInventory> {
    let reader = recovered.object_metadata.retained_reader()?;
    cut.validate(recovered, &reader)?;
    #[cfg(feature = "transaction-gc-offset-moving")]
    if let Some(selected) = &recovered.selected_control {
        if let Some(witness) = selected.trace_rebind() {
            if witness.payload().matches_cut(cut)? {
                // Resolve ONLY through opaque carried records in THIS selected
                // inventory. Ordinary suffixes and arbitrary new baselines do
                // not become E membership merely because their IDs match.
                return inventory(recovered, |candidate| {
                    Ok(candidate.moving_witness().is_some_and(|w| {
                        w.batch() == selected.id()
                            && w.record().roles
                                & crate::runtime::transaction::persist::direct_move::MOVE_RETAINED_E
                                != 0
                    }))
                });
            }
        }
    }
    inventory(recovered, |candidate| cut.covers(candidate))
}
pub(crate) fn current_inventory(recovered: &RecoveredRegion) -> Result<RetainedObjectInventory> {
    inventory(recovered, |candidate| {
        #[cfg(feature = "transaction-gc-offset-moving")]
        if let Some(w) = candidate.moving_witness() {
            ensure!(
                recovered
                    .selected_control
                    .as_ref()
                    .is_some_and(|c| c.id() == w.batch()),
                "moving current candidate has another baseline"
            );
        }
        if let Some(witness) = candidate.carried_witness() {
            ensure!(
                recovered
                    .selected_control
                    .as_ref()
                    .is_some_and(|c| c.id() == witness.batch()),
                "current candidate has another carried baseline"
            );
        }
        Ok(candidate.is_current_role())
    })
}
fn inventory(
    recovered: &RecoveredRegion,
    include: impl Fn(&ObjectCandidate) -> Result<bool>,
) -> Result<RetainedObjectInventory> {
    let entries = recovered.object_metadata.retained_selected(include)?;
    let versions = entries
        .iter()
        .map(|(&id, (_, candidate))| Ok((id, candidate.key()?.1)))
        .collect::<Result<_>>()?;
    let regions = recovered
        .object_metadata
        .regions
        .iter()
        .map(|r| (r.byte_base, r.reader.clone()))
        .collect();
    Ok(RetainedObjectInventory {
        entries,
        versions,
        regions,
        source: recovered.cloned_mapped_region_source(),
    })
}
