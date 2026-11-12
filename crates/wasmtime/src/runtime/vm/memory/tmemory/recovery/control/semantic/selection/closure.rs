//! No bundle exists while these semantic gates are incomplete. Each stage owns
//! only private construction data and moves finished maps into the final bundle.
use super::super::super::attempts::{AttemptEntry, AttemptStream, ControlAttemptMetadata};
use super::super::super::carriers::RangedCarrierScanCursor;
use super::*;
use super::{plan::PlanCursor, protection::ProtectionCursor, read::EnvelopeCursor};
use std::ops::Bound::{Excluded, Unbounded};

type StreamKey = (ControlScope, u32);
type ObjectKey = (u64, u32);
#[derive(Clone, Copy, Debug)]
enum Phase {
    Envelope,
    Carriers,
    Refs,
    Route,
    Physical,
    Floors,
    Streams,
    ScopeCounts,
    Roots,
    Plans,
    Born,
    Authority,
    Provenance,
    Ordinary,
    Join,
    Copies,
    Cleanup,
    Done,
}
#[derive(Debug)]
pub(super) struct SelectionClosure {
    seal: ControlSeal,
    attempts: Arc<ControlAttemptMetadata>,
    phase: Phase,
    envelope_cursor: Option<EnvelopeCursor>,
    envelope: Option<ControlEnvelope>,
    carriers: Option<RangedCarrierScanCursor>,
    records: Option<std::vec::IntoIter<ControlCarrier>>,
    selected_carriers: Vec<AttemptEntry>,
    ordinal: usize,
    contract: Option<CaptureContract>,
    floors: BTreeMap<ControlScope, ControlFloors>,
    counts: BTreeMap<ControlScope, u64>,
    object_floor: u64,
    birth_floor: u32,
    certificates: BTreeMap<(u32, u64, usize), GcCopyCertificate>,
    ordered_certificates: Vec<GcCopyCertificate>,
    inventories: BTreeMap<ControlScope, Arc<PhysicalInventory>>,
    region_inventories: Vec<Arc<PhysicalInventory>>,
    physical: Option<PhysicalInventoryCursor>,
    region: u32,
    roots: Vec<CarriedRootFact>,
    sizes: Vec<CarriedSizeFact>,
    scope_after: Option<ControlScope>,
    stream_after: Option<StreamKey>,
    plan: Option<PlanCursor>,
    replay_streams: BTreeMap<StreamKey, SelectedStreamReplay>,
    prepared: BTreeMap<StreamKey, CommittedStreamCursor>,
    protection: Option<ProtectionCursor>,
    protection_ordinal: usize,
    provenance: GcCopyOriginIndex,
    canonical: BTreeMap<
        ObjectKey,
        (
            crate::runtime::transaction::persist::GcPublicationOrigin,
            u32,
        ),
    >,
    ordinary: BTreeMap<ObjectKey, copy_origins::OrdinaryCopyOrigin>,
    ordinary_cursor: Option<(StreamKey, CommittedStreamCursor)>,
    selected_copies: BTreeMap<ObjectKey, GcCopyCertificate>,
    copies: Vec<CarriedCopyWitness>,
    #[cfg(feature = "transaction-address-offset")]
    chain_members: Vec<crate::runtime::transaction::persist::gc_control::ChainMember>,
    root_slot: usize,
}
impl SelectionClosure {
    pub(super) fn new(seal: ControlSeal, attempts: Arc<ControlAttemptMetadata>) -> Self {
        Self {
            seal,
            attempts,
            phase: Phase::Envelope,
            envelope_cursor: Some(EnvelopeCursor::new(seal)),
            envelope: None,
            carriers: None,
            records: None,
            selected_carriers: Vec::new(),
            ordinal: 0,
            contract: None,
            floors: BTreeMap::new(),
            counts: BTreeMap::new(),
            object_floor: 0,
            birth_floor: 0,
            certificates: BTreeMap::new(),
            ordered_certificates: Vec::new(),
            inventories: BTreeMap::new(),
            region_inventories: Vec::new(),
            physical: None,
            region: 0,
            roots: Vec::new(),
            sizes: Vec::new(),
            scope_after: None,
            stream_after: None,
            plan: None,
            replay_streams: BTreeMap::new(),
            prepared: BTreeMap::new(),
            protection: None,
            protection_ordinal: 0,
            provenance: GcCopyOriginIndex::new(),
            canonical: BTreeMap::new(),
            ordinary: BTreeMap::new(),
            ordinary_cursor: None,
            selected_copies: BTreeMap::new(),
            copies: Vec::new(),
            #[cfg(feature = "transaction-address-offset")]
            chain_members: Vec::new(),
            root_slot: 0,
        }
    }
    fn contract(&self) -> &CaptureContract {
        self.contract.as_ref().unwrap()
    }
    fn id(&self) -> ControlBatchId {
        self.envelope.as_ref().unwrap().id
    }
    fn captured(&self, scope: ControlScope, stream: u32) -> Option<&CapturedStream> {
        self.contract()
            .streams
            .binary_search_by_key(&(scope, stream), |s| (s.scope, s.stream))
            .ok()
            .map(|i| &self.contract().streams[i])
    }
    pub(super) fn step(
        &mut self,
        reader: &GcPageReader,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let mut p = SourcePreparation::default();
        if budget.work == 0 {
            return Ok(p);
        }
        // A stage may delegate several actual ranges, but never drains a child
        // after its allowance is exhausted or hides another full validation.
        match self.phase {
            Phase::Envelope => {
                p = reader.with_region_view(self.seal.region, |view| {
                    self.envelope_cursor.as_mut().unwrap().step(view, budget)
                })?;
                if p.done {
                    let envelope = self.envelope_cursor.take().unwrap().finish()?;
                    self.carriers = Some(CarrierScanCursor::from_attempts_ranged(
                        envelope.clone(),
                        Arc::clone(&self.attempts),
                    )?);
                    self.envelope = Some(envelope);
                    self.phase = Phase::Carriers;
                }
            }
            Phase::Carriers => {
                p = reader.with_region_view(self.seal.region, |view| {
                    self.carriers
                        .as_mut()
                        .unwrap()
                        .step(view, self.seal.region, budget)
                })?;
                if p.done {
                    let records = self.carriers.take().unwrap().finish()?;
                    self.records = Some(records.into_iter());
                    self.phase = Phase::Refs;
                }
            }
            Phase::Refs => {
                if let Some(a) = self
                    .attempts
                    .entries(AttemptStream::Carrier)
                    .get(self.ordinal)
                    .copied()
                {
                    if a.entry.tx_meta & 1 != 0 && a.entry.logical_id == self.id().nonce {
                        self.selected_carriers.push(a);
                    }
                    self.ordinal += 1;
                } else {
                    self.ordinal = 0;
                    self.phase = Phase::Route;
                }
                p.work = 1;
            }
            Phase::Route => {
                if let Some(record) = self.records.as_mut().unwrap().next() {
                    self.route(record)?;
                    self.ordinal += 1;
                } else {
                    ensure!(
                        self.contract.is_some(),
                        "selected control has no complete capture contract"
                    );
                    ensure!(
                        self.contract().regions.len() == reader.region_count()? as usize,
                        "capture mapped region count mismatch"
                    );
                    ensure!(
                        self.floors.len() == self.contract().regions.len(),
                        "capture floors do not cover mapped scopes"
                    );
                    self.physical = Some(PhysicalInventoryCursor::new(0));
                    self.phase = Phase::Physical;
                    self.ordinal = 0;
                    self.ordered_certificates = Vec::with_capacity(self.certificates.len());
                }
                p.work = 1;
            }
            Phase::Physical => {
                let more = reader.with_region_view(self.region, |view| {
                    self.physical.as_mut().unwrap().step(view, budget)
                })?;
                p.bytes = more.bytes;
                p.work = more.work;
                if more.complete {
                    let inv = Arc::new(self.physical.take().unwrap().finish()?);
                    ensure!(
                        self.contract().regions[self.region as usize] == inv.scope,
                        "capture mapped region identity mismatch"
                    );
                    ensure!(
                        self.floors.contains_key(&inv.scope),
                        "capture scope has no floors"
                    );
                    self.inventories.insert(inv.scope, Arc::clone(&inv));
                    self.region_inventories.push(inv);
                    self.region += 1;
                    if self.region == reader.region_count()? {
                        self.phase = Phase::Floors;
                    } else {
                        self.physical = Some(PhysicalInventoryCursor::new(self.region));
                    }
                }
            }
            Phase::Floors => {
                let next = match self.scope_after {
                    Some(k) => self.floors.range((Excluded(k), Unbounded)).next(),
                    None => self.floors.first_key_value(),
                };
                if let Some((&scope, f)) = next {
                    self.scope_after = Some(scope);
                    self.object_floor = self.object_floor.max(f.next_object_id);
                    self.birth_floor = self.birth_floor.max(f.next_stream_id);
                    self.counts.insert(scope, 0);
                    if scope == self.id().scope {
                        ensure!(
                            f.next_control_serial > self.id().serial
                                && f.next_attempt_nonce > self.id().nonce,
                            "capture control allocation floor too low"
                        );
                    }
                } else {
                    self.scope_after = None;
                    self.phase = Phase::Streams;
                }
                p.work = 1;
            }
            Phase::Streams => {
                if let Some(s) = self.contract().streams.get(self.ordinal) {
                    namespace(s.stream)?;
                    let f = self
                        .floors
                        .get(&s.scope)
                        .context("capture stream has unmapped scope")?;
                    let commits = s.state.application_commits();
                    let key = s.scope;
                    if closed_cuts::is_application_log_stream(s.stream) {
                        ensure!(
                            f.next_stream_id > s.stream,
                            "capture stream allocation floor too low"
                        );
                    } else {
                        ensure!(
                            commits == 0,
                            "maintenance stream contributes application commits"
                        );
                    }
                    let count = self
                        .counts
                        .get_mut(&key)
                        .context("capture count scope missing")?;
                    *count = count
                        .checked_add(commits)
                        .context("capture count overflow")?;
                    self.ordinal += 1;
                } else {
                    self.ordinal = 0;
                    self.phase = Phase::ScopeCounts;
                }
                p.work = 1;
            }
            Phase::ScopeCounts => {
                if let Some((scope, count)) = self.counts.pop_first() {
                    let f = &self.floors[&scope];
                    ensure!(
                        f.forgotten_application_commits.checked_add(count)
                            == Some(f.application_commits),
                        "capture application count mismatch"
                    );
                } else {
                    self.phase = Phase::Roots;
                }
                p.work = 1;
            }
            Phase::Roots => {
                if let Some(root) = self.roots.get(self.ordinal) {
                    if let Some(id) = root.roots.get(self.root_slot) {
                        ensure!(
                            *id < self.object_floor,
                            "capture root exceeds object allocation frontier"
                        );
                        self.root_slot += 1;
                    } else {
                        self.root_slot = 0;
                        self.ordinal += 1;
                    }
                } else {
                    self.ordinal = 0;
                    self.phase = Phase::Plans;
                }
                p.work = 1;
            }
            Phase::Plans | Phase::Born => {
                if let Some(plan) = self.plan.as_mut() {
                    let key = self.stream_after.context("active plan key missing")?;
                    let inv = &self.inventories[&key.0];
                    let empty = PhysicalStream::default();
                    let physical = inv.streams.get(&key.1).unwrap_or(&empty);
                    p = reader
                        .with_region_view(key.0.region, |view| plan.step(view, physical, budget))?;
                    if p.done {
                        let (plan, cursor) = self.plan.take().unwrap().finish()?;
                        if let Some(cursor) = cursor {
                            if closed_cuts::is_application_log_stream(key.1) {
                                self.prepared.insert(key, cursor);
                            }
                        }
                        self.replay_streams.insert(key, plan);
                    }
                } else if matches!(self.phase, Phase::Plans) {
                    if let Some(s) = self.contract().streams.get(self.ordinal) {
                        let key = (s.scope, s.stream);
                        let empty = PhysicalStream::default();
                        let physical = self
                            .inventories
                            .get(&s.scope)
                            .context("captured scope inventory missing")?
                            .streams
                            .get(&s.stream)
                            .unwrap_or(&empty);
                        self.plan = Some(PlanCursor::new(
                            self.id(),
                            s.scope,
                            s.stream,
                            Some((self.ordinal, s)),
                            physical,
                        )?);
                        self.stream_after = Some(key);
                        self.ordinal += 1;
                    } else {
                        self.stream_after = None;
                        self.region = 0;
                        self.ordinal = 0;
                        self.phase = Phase::Born;
                    }
                    p.work = 1;
                } else {
                    let inv = &self.region_inventories[self.region as usize];
                    let next = match self.stream_after {
                        Some((_, s)) => inv.streams.range((Excluded(s), Unbounded)).next(),
                        None => inv.streams.first_key_value(),
                    };
                    if let Some((&stream, physical)) = next {
                        let key = (inv.scope, stream);
                        if !self.replay_streams.contains_key(&key) {
                            ensure!(
                                closed_cuts::is_application_log_stream(stream)
                                    && stream >= self.birth_floor,
                                "visible stream absent from capture contract and ineligible for untrimmed birth"
                            );
                            self.plan = Some(PlanCursor::new(
                                self.id(),
                                inv.scope,
                                stream,
                                None,
                                physical,
                            )?);
                        }
                        self.stream_after = Some(key);
                    } else {
                        self.region += 1;
                        self.stream_after = None;
                        if self.region as usize == self.region_inventories.len() {
                            self.region = 0;
                            self.ordinal = 0;
                            self.phase = Phase::Authority;
                        }
                    }
                    p.work = 1;
                }
            }
            Phase::Authority => {
                p = self.authority(reader, budget)?;
            }
            Phase::Provenance => {
                if let Some((_, c)) = self.certificates.pop_first() {
                    let f = self
                        .floors
                        .get(&ref_scope(c.expected))
                        .context("capture copy floor missing")?;
                    ensure!(
                        f.next_object_id > c.origin.initial.object
                            && f.next_copy_serial > c.serial
                            && f.next_gc_epoch > c.epoch,
                        "capture copy allocation floor too low"
                    );
                    let scope = ref_scope(c.origin.initial);
                    ensure!(
                        self.floors.contains_key(&scope),
                        "carried copy storage scope is not mapped"
                    );
                    ensure!(
                        closed_cuts::is_application_log_stream(c.origin.stream),
                        "carried copy origin is not an application stream"
                    );
                    ensure!(
                        self.replay_streams.contains_key(&(scope, c.origin.stream)),
                        "carried copy origin stream is not inventoried"
                    );
                    let key = (c.origin.initial.object, c.origin.initial.version);
                    if let Some(previous) = self.canonical.insert(key, (c.origin, c.kind)) {
                        ensure!(
                            previous == (c.origin, c.kind),
                            "conflicting global carried copy origin"
                        );
                    }
                    self.provenance.admit_committed(c)?;
                    self.ordered_certificates.push(c);
                } else {
                    self.phase = Phase::Ordinary;
                }
                p.work = 1;
            }
            Phase::Ordinary => {
                if let Some((key, cursor)) = &mut self.ordinary_cursor {
                    let physical = &self.inventories[&key.0].streams;
                    let empty = PhysicalStream::default();
                    let physical = physical.get(&key.1).unwrap_or(&empty);
                    let region = key.0.region;
                    let ordinary = &mut self.ordinary;
                    let more = reader.with_region_view(region, |view| {
                        cursor.step_ranged(view, physical, budget, &mut |event| {
                            if let CommittedScanEvent::Entry {
                                entry,
                                position,
                                publication,
                            } = event
                            {
                                if entry.role()? == TxLogEntryRole::TObjectPub {
                                    if let Ok((_, object)) =
                                        unpack_object_granule_id(entry.logical_id)
                                    {
                                        let raw = copy_origins::OrdinaryCopyOrigin {
                                            region,
                                            publication,
                                            position,
                                            entry,
                                        };
                                        if let Some(previous) =
                                            ordinary.insert((object, entry.version), raw)
                                        {
                                            ensure!(
                                                previous == raw,
                                                "conflicting global ordinary publication"
                                            );
                                        }
                                    }
                                }
                            }
                            Ok(())
                        })
                    })?;
                    p.bytes = more.bytes;
                    p.work = more.operations as u64;
                    if more.status != ScanStatus::More {
                        self.ordinary_cursor = None;
                    }
                } else if let Some((key, cursor)) = self.prepared.pop_first() {
                    self.ordinary_cursor = Some((key, cursor));
                    p.work = 1;
                } else {
                    self.ordinal = 0;
                    self.phase = Phase::Join;
                    p.work = 1;
                }
            }
            Phase::Join => {
                if let Some(&c) = self.ordered_certificates.get(self.ordinal) {
                    let key = (c.origin.initial.object, c.origin.initial.version);
                    if let Some(raw) = self.ordinary.get(&key) {
                        ensure!(
                            raw.bind(c.origin.initial, c.kind)? == c.origin,
                            "carried copy conflicts with ordinary origin"
                        );
                    } else {
                        ensure!(
                            self.covers(c.origin)?,
                            "carried copy has neither covered nor retained ordinary origin"
                        );
                    }
                    self.selected_copies.insert(key, c);
                    self.ordinal += 1;
                } else {
                    self.copies = Vec::with_capacity(self.selected_copies.len());
                    self.phase = Phase::Copies;
                }
                p.work = 1;
            }
            Phase::Copies => {
                if let Some((_, certificate)) = self.selected_copies.pop_first() {
                    self.copies.push(CarriedCopyWitness {
                        certificate,
                        batch: self.id(),
                    });
                } else {
                    self.phase = Phase::Cleanup;
                }
                p.work = 1;
            }
            Phase::Cleanup => {
                // Destructors must not conceal a whole-map walk at finish.
                if self.canonical.pop_first().is_some() {
                } else if self.ordinary.pop_first().is_some() {
                } else if self.provenance.discard_one() {
                } else {
                    self.phase = Phase::Done;
                }
                p.work = 1;
            }
            Phase::Done => {}
        }
        p.done = matches!(self.phase, Phase::Done);
        Ok(p)
    }
    fn route(&mut self, record: ControlCarrier) -> Result<()> {
        let key = record.payload.root_key()?;
        match record.payload {
            #[cfg(feature = "transaction-address-offset")]
            ControlPayload::ChainMember(member) => self.chain_members.push(member),
            ControlPayload::CaptureContract(c) => {
                ensure!(
                    self.contract.replace(c).is_none(),
                    "duplicate capture contract"
                );
            }
            ControlPayload::Floors(f) => {
                ensure!(
                    self.floors.insert(f.scope, f).is_none(),
                    "duplicate scoped floors"
                );
            }
            ControlPayload::Copy(bytes) => {
                let c = GcCopyCertificate::decode(&bytes)?;
                self.certificates
                    .insert((c.expected.region, c.serial, self.ordinal), c);
            }
            ControlPayload::Global { version, roots, .. }
            | ControlPayload::Table { version, roots, .. } => self.roots.push(CarriedRootFact {
                key: key.context("carried root key missing")?,
                version,
                roots,
            }),
            ControlPayload::Size {
                instance,
                memory,
                version,
                pages,
            } => self.sizes.push(CarriedSizeFact {
                instance,
                memory,
                version,
                pages,
            }),
            ControlPayload::Cut(_) => {}
        }
        Ok(())
    }
    fn authority(
        &mut self,
        reader: &GcPageReader,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        if let Some(protect) = self.protection.as_mut() {
            let p = reader.with_region_view(self.seal.region, |view| protect.step(view, budget))?;
            if p.done {
                self.protection = None;
                self.protection_ordinal += 1;
            }
            return Ok(p);
        }
        let mut p = SourcePreparation::default();
        p.work = 1;
        let Some(s) = self.contract().streams.get(self.ordinal) else {
            self.ordinal = 0;
            self.phase = Phase::Provenance;
            return Ok(p);
        };
        if let CapturedStreamState::SupersededPrefix(prefix) = &s.state {
            ensure!(
                self.contract().dependencies == CaptureDependencyPolicy::RetainImmutableLayouts,
                "maintenance supersession lacks dependency mode"
            );
            match prefix.replacement {
                MaintenanceReplacement::Pgc { through_epoch } => {
                    ensure!(
                        self.floors
                            .get(&s.scope)
                            .context("PGC scope lacks floors")?
                            .next_gc_epoch
                            > through_epoch,
                        "PGC reset epoch floor too low"
                    );
                }
                MaintenanceReplacement::PreviousControl
                | MaintenanceReplacement::PreviousCarriers => {
                    ensure!(
                        s.scope == self.id().scope,
                        "control history replacement requires selected publisher scope"
                    );
                    let record = if prefix.replacement == MaintenanceReplacement::PreviousControl {
                        (self.protection_ordinal == 0)
                            .then_some((self.seal.position(), self.seal.entry()))
                    } else {
                        self.selected_carriers
                            .get(self.protection_ordinal)
                            .map(|a| (a.position, a.entry))
                    };
                    if let Some((position, entry)) = record {
                        self.protection = Some(ProtectionCursor::new(prefix, position, entry)?);
                        return Ok(p);
                    }
                }
            }
        }
        self.ordinal += 1;
        self.protection_ordinal = 0;
        Ok(p)
    }
    fn covers(
        &self,
        origin: crate::runtime::transaction::persist::GcPublicationOrigin,
    ) -> Result<bool> {
        let Some(captured) = self.captured(ref_scope(origin.initial), origin.stream) else {
            bail!("stream absent from validated contract");
        };
        let cut = match &captured.state {
            CapturedStreamState::Abandoned(a) => {
                return a.last_committed.map_or(Ok(false), |b| {
                    origin_before(
                        origin.final_log_block,
                        origin.final_log_generation,
                        origin.final_log_sequence,
                        origin.final_log_entry,
                        b.position,
                    )
                });
            }
            CapturedStreamState::Closed(c) => c,
            _ => return Ok(false),
        };
        if origin.final_log_sequence < cut.closed.sequence {
            return Ok(true);
        }
        if origin.final_log_sequence > cut.closed.sequence {
            return Ok(false);
        }
        ensure!(
            origin.final_log_block == cut.closed.block
                && origin.final_log_generation == cut.closed.generation,
            "copy origin differs from covered boundary identity"
        );
        let end = origin
            .final_log_entry
            .checked_add(1)
            .context("origin final LP entry overflow")?;
        if end == cut.closed.entry {
            ensure!(
                origin.txid == cut.final_txid,
                "copy origin closing txid mismatch"
            );
        }
        Ok(end <= cut.closed.entry)
    }
    pub(super) fn finish(self) -> Result<(ValidatedControlBundle, Vec<Arc<PhysicalInventory>>)> {
        ensure!(
            matches!(self.phase, Phase::Done),
            "selected semantic closure incomplete"
        );
        let bundle = ValidatedControlBundle {
            envelope: self.envelope.unwrap(),
            contract: self.contract.unwrap(),
            floors: self.floors,
            inventories: self.inventories,
            replay_streams: self.replay_streams,
            copies: self.copies,
            #[cfg(feature = "transaction-address-offset")]
            chain_members: self.chain_members,
            roots: self.roots,
            sizes: self.sizes,
            selected_seal: self.seal,
            selected_carriers: self.selected_carriers,
        };
        #[cfg(feature = "transaction-address-offset")]
        bundle.validate_chain_members()?;
        Ok((bundle, self.region_inventories))
    }
}
