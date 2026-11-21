//! Incremental canonical validation BEFORE latest-version selection.
//! Inputs are existing authenticated ObjectCandidates, never bare caller IDs.
use super::*;
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};
use core::ops::Bound::{Excluded, Unbounded};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Collect,
    Certificates,
    JoinReady,
    DrainSerials,
    DrainSuccessors,
    DrainLatest,
    Reduce,
    Done,
}

#[derive(Debug)]
pub(crate) struct CanonicalCandidateCursor {
    snapshot: bool,
    phase: Phase,
    groups: BTreeMap<(u64, u32), (usize, ObjectCandidate)>,
    serials: BTreeMap<(GcCopyScope, u64), GcCopyCertificate>,
    successors: BTreeMap<(GcCopyScope, u64), GcCopyCertificate>,
    latest: BTreeMap<(GcCopyScope, u64, u32), GcCopyCertificate>,
    serial_cursor: Option<(GcCopyScope, u64)>,
    entries: BTreeMap<u64, (usize, ObjectCandidate)>,
    versions: BTreeMap<u64, u32>,
    poisoned: bool,
}

impl CanonicalCandidateCursor {
    pub(crate) fn new() -> Self {
        Self {
            snapshot: false,
            phase: Phase::Collect,
            groups: BTreeMap::new(),
            serials: BTreeMap::new(),
            successors: BTreeMap::new(),
            latest: BTreeMap::new(),
            serial_cursor: None,
            entries: BTreeMap::new(),
            versions: BTreeMap::new(),
            poisoned: false,
        }
    }

    /// In addition to canonical candidates, accept actual committed suffix
    /// certificates and join them to authenticated ordinary/carried anchors.
    pub(crate) fn new_snapshot() -> Self {
        let mut cursor = Self::new();
        cursor.snapshot = true;
        cursor
    }

    /// One fixed-size metadata candidate per charged outer scan/reduction unit.
    /// Uses the same selected_entry/join checks as RecoveredObjectMetadata.
    pub(crate) fn admit(&mut self, region: u32, candidate: ObjectCandidate) -> Result<()> {
        if self.poisoned || self.phase != Phase::Collect {
            self.poisoned = true;
            bail!("canonical candidate collection is closed");
        }
        let result = self.admit_inner(region, candidate);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn admit_inner(&mut self, region: u32, candidate: ObjectCandidate) -> Result<()> {
        candidate.selected_entry()?;
        ensure!(
            candidate.region() == region,
            "object candidate region mismatch"
        );
        if let Some(&certificate) = candidate.certificate() {
            self.record_certificate(certificate)?;
        }
        let key = candidate.key()?;
        let chosen = match self.groups.get(&key) {
            Some((_, previous)) => *previous.join(&candidate)?,
            None => candidate,
        };
        self.groups.insert(key, (usize::try_from(region)?, chosen));
        Ok(())
    }

    /// One charged metadata unit, ONLY after the record CRC AND matching
    /// transaction Commit. The outer scanner preserves physical commit order.
    pub(crate) fn admit_committed_certificate(
        &mut self,
        certificate: GcCopyCertificate,
    ) -> Result<()> {
        if self.poisoned
            || self.phase != Phase::Collect
            || !self.snapshot
            || !<crate::runtime::transaction::SelectedGcFormat as crate::runtime::transaction::GcRecordFormat>::GC_COPIES_SURVIVORS
            || certificate.is_witness()
        {
            self.poisoned = true;
            bail!("committed copy suffix is not admissible here");
        }
        let result = self.record_certificate(certificate);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn record_certificate(&mut self, certificate: GcCopyCertificate) -> Result<()> {
        certificate.validate()?;
        let scope = GcCopyScope::of(certificate.origin.initial);
        if let Some(previous) = self
            .serials
            .insert((scope, certificate.serial), certificate)
        {
            ensure!(
                previous == certificate,
                "conflicting GC copy certificate serial"
            );
        }
        if certificate.predecessor_serial != 0 {
            if let Some(previous) = self
                .successors
                .insert((scope, certificate.predecessor_serial), certificate)
            {
                ensure!(previous == certificate, "forked GC copy successor");
            }
        }
        Ok(())
    }

    /// O(1). Do not reduce latest versions until the complete input was joined.
    pub(crate) fn seal(&mut self) -> Result<()> {
        if self.poisoned || self.phase != Phase::Collect {
            self.poisoned = true;
            bail!("canonical candidate collection is closed");
        }
        self.phase = Phase::Certificates;
        Ok(())
    }

    /// No source reads. Each work unit validates one fixed certificate, drops
    /// one temporary entry, or transfers one canonical object/version. There
    /// is no terminal map clone, full sort, or hidden whole-map destructor.
    pub(crate) fn step(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        if self.poisoned || self.phase == Phase::Collect {
            self.poisoned = true;
            bail!("canonical reduction requires sealed input");
        }
        let mut progress = SourcePreparation::default();
        while progress.work < budget.work && self.phase != Phase::Done {
            if let Err(error) = self.unit() {
                self.poisoned = true;
                return Err(error);
            }
            progress.work += 1;
        }
        progress.done = self.phase == Phase::Done;
        Ok(progress)
    }

    /// Snapshot consumers must resolve every no-C object replay before latest
    /// reduction discards old versions. Stop at the authenticated all-version
    /// join; normal `step` resumes reduction after the consumer finishes.
    pub(crate) fn step_join(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        if self.poisoned
            || !self.snapshot
            || !matches!(self.phase, Phase::Certificates | Phase::JoinReady)
        {
            self.poisoned = true;
            bail!("snapshot canonical join is not available");
        }
        let mut p = SourcePreparation::default();
        while p.work < budget.work && self.phase != Phase::JoinReady {
            if let Err(error) = self.unit() {
                self.poisoned = true;
                return Err(error);
            }
            p.work += 1;
        }
        p.done = self.phase == Phase::JoinReady;
        Ok(p)
    }

    /// Exact no-C redirect_metadata binding: only a regional APP ordinary
    /// publication can justify an object replay. A reserved-stream LP cannot
    /// mint an origin, but an identical entry replay may use that existing one.
    /// The candidate carries the checked final copy, not a fabricated LP.
    pub(crate) fn replay_candidate(
        &self,
        region: u32,
        entry: TxLogEntry,
    ) -> Result<ObjectCandidate> {
        ensure!(
            !self.poisoned && self.snapshot && self.phase == Phase::JoinReady,
            "object replay requires a complete canonical join"
        );
        let (_, object) = unpack_object_granule_id(entry.logical_id)?;
        let (_, candidate) = self
            .groups
            .get(&(object, entry.version))
            .context("object replay has no canonical ordinary publication")?;
        let ordinary = candidate
            .ordinary_origin()
            .context("object replay has no canonical ordinary publication")?;
        ensure!(
            ordinary.region == region && ordinary.entry == entry,
            "object replay differs from canonical ordinary publication"
        );
        candidate.winner()?;
        Ok(*candidate)
    }

    fn unit(&mut self) -> Result<()> {
        match self.phase {
            Phase::Certificates => {
                let lower = self.serial_cursor.map_or(Unbounded, Excluded);
                let Some((&key, &certificate)) = self.serials.range((lower, Unbounded)).next()
                else {
                    self.phase = Phase::JoinReady;
                    return Ok(());
                };
                let (scope, _) = key;
                let object = (
                    scope,
                    certificate.origin.initial.object,
                    certificate.origin.initial.version,
                );
                let previous = self.latest.insert(object, certificate);
                if let Some(previous) = previous {
                    ensure!(
                        certificate.origin == previous.origin && certificate.kind == previous.kind,
                        "distinct committed ordinary origins for equal object version"
                    );
                    ensure!(
                        certificate.predecessor_serial >= previous.serial,
                        "GC copy certificate bypasses an observed predecessor"
                    );
                }
                if let Some(previous) = self.serials.get(&(scope, certificate.predecessor_serial)) {
                    ensure!(
                        certificate.origin == previous.origin
                            && certificate.kind == previous.kind
                            && certificate.expected == previous.replacement,
                        "GC copy predecessor belongs to a different origin, kind, or source"
                    );
                }
                if self.snapshot {
                    // Reuse the production binding/contiguous-chain validator.
                    // The window contains at most TWO fixed-size certificates;
                    // global duplicate/fork/old-version checks use our maps.
                    let mut window = GcCopyOriginIndex::new();
                    if let Some(previous) = previous {
                        window.admit_committed(previous)?;
                    }
                    window.admit_committed(certificate)?;
                    let key = (
                        certificate.origin.initial.object,
                        certificate.origin.initial.version,
                    );
                    let (region, anchor) = *self.groups.get(&key).context(
                        "GC certificate has neither retained ordinary nor selected carried origin",
                    )?;
                    let next = if let Some(raw) = anchor.ordinary_origin() {
                        let bound = ObjectCandidate::from_ordinary(*raw, Some(certificate))?;
                        if let Some(old) = anchor.certificate() {
                            if old.serial > certificate.serial {
                                anchor
                            } else {
                                anchor.with_committed_successor(certificate)?
                            }
                        } else {
                            bound
                        }
                    } else {
                        let old = anchor
                            .certificate()
                            .context("copy successor cannot replace moving authority")?;
                        ensure!(
                            old.origin == certificate.origin && old.kind == certificate.kind,
                            "GC copy successor changes selected canonical origin"
                        );
                        if old.serial > certificate.serial {
                            anchor
                        } else {
                            anchor.with_committed_successor(certificate)?
                        }
                    };
                    self.groups.insert(key, (region, next));
                }
                self.serial_cursor = Some(key);
            }
            Phase::JoinReady => self.phase = Phase::DrainSerials,
            Phase::DrainSerials => {
                if self.serials.pop_first().is_none() {
                    self.phase = Phase::DrainSuccessors;
                }
            }
            Phase::DrainSuccessors => {
                if self.successors.pop_first().is_none() {
                    self.phase = Phase::DrainLatest;
                }
            }
            Phase::DrainLatest => {
                if self.latest.pop_first().is_none() {
                    self.phase = Phase::Reduce;
                }
            }
            Phase::Reduce => {
                if let Some(((object, version), candidate)) = self.groups.pop_first() {
                    self.entries.insert(object, candidate);
                    self.versions.insert(object, version);
                } else {
                    self.phase = Phase::Done;
                }
            }
            Phase::Collect => bail!("canonical candidate input is not sealed"),
            Phase::Done => {}
        }
        Ok(())
    }

    /// Transfer the two finished maps without iterating or cloning either.
    pub(crate) fn finish(
        self,
    ) -> Result<(BTreeMap<u64, (usize, ObjectCandidate)>, BTreeMap<u64, u32>)> {
        ensure!(
            !self.poisoned && self.phase == Phase::Done,
            "canonical candidate reduction is incomplete"
        );
        Ok((self.entries, self.versions))
    }
}

#[cfg(test)]
mod tests;
