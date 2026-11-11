//! Pre-F validation and optional final-capture decoding. All ordinary inputs come from the existing
//! committed metadata scanner; carried inputs come only from the owned opaque
//! selected bundle. The caller checks its preparation stamp before every slice
//! and at exclusive handoff. Completion is not a durable omission receipt.
use super::super::resident_winners::ResidentWinnerBuilder;
use super::*;
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};
mod record;
pub(crate) use record::{RecordCursor as FramedRecordCursor, RecordFrame as FramedRecordHeader};
use record::{RecordCursor, RecordFrame};

/// Complete decoded nonobject values, not a commit or retirement capability.
/// Construction and partial values remain private to the validation cursor.
#[derive(Debug)]
pub(crate) struct ValidatedNonobjectFacts {
    facts: NonobjectFacts,
    #[cfg(feature = "transaction-gc-offset-moving")]
    physical_roots: Vec<crate::runtime::transaction::persist::direct_move::DirectMoveRoot>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    physical_roots_available: bool,
}
impl ValidatedNonobjectFacts {
    pub(crate) fn facts(&self) -> &NonobjectFacts {
        &self.facts
    }
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(crate) fn physical_roots(
        &self,
    ) -> Result<&[crate::runtime::transaction::persist::direct_move::DirectMoveRoot]> {
        ensure!(
            self.physical_roots_available,
            "moving control requires exact physical root evidence"
        );
        Ok(&self.physical_roots)
    }
    #[cfg(not(feature = "transaction-gc-offset-moving"))]
    pub(crate) fn into_facts(self) -> NonobjectFacts {
        self.facts
    }
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(crate) fn into_parts(
        self,
    ) -> Result<(
        NonobjectFacts,
        Vec<crate::runtime::transaction::persist::direct_move::DirectMoveRoot>,
    )> {
        self.physical_roots()?;
        Ok((self.facts, self.physical_roots))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Observed {
    Ordinary(OrdinaryPublication),
    CarriedRoot(usize),
    CarriedSize(usize),
    #[cfg(feature = "transaction-gc-offset-moving")]
    PhysicalRoot(usize),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Collect,
    CarriedPhysical,
    CarriedRoots,
    CarriedSizes,
    Reduce,
    Bases,
    Global,
    Unknown,
    UnknownRead,
    UnknownResult,
    Selected,
    CopyCarried,
    SelectedRead,
    Payload,
    #[cfg(feature = "transaction-address-offset")]
    TargetRead,
    #[cfg(feature = "transaction-address-offset")]
    TargetPrefix,
    DrainRegional,
    DrainLatest,
    DrainGlobal,
    DrainBases,
    DrainPhysical,
    Done,
}
#[cfg(feature = "transaction-address-offset")]
#[derive(Clone, Copy, Debug)]
struct DirectSlot {
    identity: crate::runtime::transaction::ObjectId,
    reference: crate::runtime::transaction::direct_address::PersistentDirectRef,
    #[cfg(feature = "transaction-gc-offset-moving")]
    bytes: [u8; 16],
}

/// Private, owned all-version join plus selected ordinary root/size checks.
/// It deliberately returns no RecoveredRegion or fabricated empty undo facts.
/// RAM grows with admitted metadata. Successful cleanup is staged; allocator,
/// syscall and cancellation/error destruction costs are not real-time bounds.
#[derive(Debug)]
pub(crate) struct NonobjectValidationCursor {
    bundle: Option<Arc<ValidatedControlBundle>>,
    phase: Phase,
    groups: BTreeMap<(Key, u32), Observed>,
    selected: BTreeMap<Key, (u32, Observed)>,
    regional: BTreeMap<u32, ResidentWinnerBuilder>,
    regional_latest: BTreeMap<(u32, u64), RecoveryWinner>,
    generic_global: BTreeMap<(u64, u32), RecoveryWinner>,
    unknown: BTreeMap<u64, OrdinaryPublication>,
    unknown_ordinal: u64,
    bases: BTreeMap<u32, u32>,
    region_at: u32,
    block_base: u32,
    generic_at: Option<(u32, u64)>,
    physical: BTreeMap<(PersistentRootKey, u32), usize>,
    carried_at: usize,
    current: Option<(Key, u32, OrdinaryPublication)>,
    current_unknown: Option<OrdinaryPublication>,
    record: Option<RecordCursor>,
    frame: Option<RecordFrame>,
    offset: usize,
    scratch: Vec<u8>,
    output: Option<ValidatedNonobjectFacts>,
    output_root: Option<RecoveredNonobjectRoot>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    output_physical: Option<crate::runtime::transaction::persist::direct_move::DirectMoveRoot>,
    copying: Option<Observed>,
    #[cfg(feature = "transaction-address-offset")]
    direct: Option<DirectSlot>,
    #[cfg(feature = "transaction-address-offset")]
    target_record: Option<RecordCursor>,
    #[cfg(feature = "transaction-address-offset")]
    target_frame: Option<RecordFrame>,
    poisoned: bool,
}
impl NonobjectValidationCursor {
    pub(crate) fn new(bundle: Option<Arc<ValidatedControlBundle>>) -> Self {
        Self {
            bundle,
            phase: Phase::Collect,
            groups: BTreeMap::new(),
            selected: BTreeMap::new(),
            regional: BTreeMap::new(),
            regional_latest: BTreeMap::new(),
            generic_global: BTreeMap::new(),
            unknown: BTreeMap::new(),
            unknown_ordinal: 0,
            bases: BTreeMap::new(),
            region_at: 0,
            block_base: 0,
            generic_at: None,
            physical: BTreeMap::new(),
            carried_at: 0,
            current: None,
            current_unknown: None,
            record: None,
            frame: None,
            offset: 0,
            scratch: Vec::new(),
            output: None,
            output_root: None,
            #[cfg(feature = "transaction-gc-offset-moving")]
            output_physical: None,
            copying: None,
            #[cfg(feature = "transaction-address-offset")]
            direct: None,
            #[cfg(feature = "transaction-address-offset")]
            target_record: None,
            #[cfg(feature = "transaction-address-offset")]
            target_frame: None,
            poisoned: false,
        }
    }
    /// Explicit materialization mode. The ordinary F gate keeps no decoded
    /// output; final capture retains values at the same validated read steps.
    pub(crate) fn new_with_facts(bundle: Option<Arc<ValidatedControlBundle>>) -> Self {
        let mut cursor = Self::new(bundle);
        cursor.output = Some(ValidatedNonobjectFacts {
            facts: NonobjectFacts::default(),
            #[cfg(feature = "transaction-gc-offset-moving")]
            physical_roots: Vec::new(),
            #[cfg(feature = "transaction-gc-offset-moving")]
            physical_roots_available: true,
        });
        cursor
    }
    /// One actual CommittedStreamCursor event, charged by the outer scanner.
    /// No bare ObjectId/value or caller-supplied commit boolean is accepted.
    pub(crate) fn admit(&mut self, region: u32, event: CommittedScanEvent) -> Result<()> {
        if self.poisoned || self.phase != Phase::Collect {
            self.poisoned = true;
            bail!("nonobject validation collection is closed");
        }
        let result = self.admit_inner(region, event);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn admit_inner(&mut self, region: u32, event: CommittedScanEvent) -> Result<()> {
        let CommittedScanEvent::Entry {
            entry,
            position,
            publication,
        } = event
        else {
            return Ok(());
        };
        if entry.role()? != TxLogEntryRole::TObjectPub {
            return Ok(());
        }
        ensure!(
            entry.validate_crc32()
                && publication.txid == entry.tx_meta >> 1
                && position.incarnation == publication.final_lp.incarnation
                && position.stream == publication.final_lp.stream,
            "nonobject publication metadata identity mismatch"
        );
        let origin = OrdinaryPublication {
            region,
            position,
            publication,
            entry,
        };
        let winner = RecoveryWinner {
            logical_id: entry.logical_id,
            version: entry.version,
            data_block: entry.data_block,
            data_offset: entry.data_offset,
        };
        // This generic policy intentionally ignores full LP identity. Typed
        // roots/sizes below preserve their stricter canonical-origin equality.
        // For no-C object entries the outer coordinator MUST first validate
        // replay_candidate at the completed all-version canonical JoinReady:
        // exact regional application entry (also for reserved replay), complete
        // origin/chain checks, and current locations supplied ONLY by canonical
        // inventory. Under those gates raw equality is equivalent to replay's
        // redirected-winner + original-origin comparison. This gate returns
        // no locations and must never be used to hydrate object records.
        self.regional
            .entry(region)
            .or_insert_with(ResidentWinnerBuilder::new)
            .push(winner)?;
        let latest = self
            .regional_latest
            .entry((region, entry.logical_id))
            .or_insert(winner);
        if latest.version < winner.version {
            *latest = winner;
        }
        let root_or_size = matches!(
            packed_granule_domain(entry.logical_id),
            Ok(PackedGranuleDomain::TGlobal
                | PackedGranuleDomain::TTable
                | PackedGranuleDomain::TMemorySize)
        );
        if closed_cuts::is_application_log_stream(publication.final_lp.stream) {
            if let Some(key) = normalize(entry.logical_id)? {
                self.insert(key, entry.version, Observed::Ordinary(origin))?;
            }
        }
        if self.bundle.is_none()
            && !root_or_size
            && unpack_object_granule_id(entry.logical_id).is_err()
        {
            // Exact no-C fallback includes TMemory/TTableSize and unknown
            // domains. Every present version's generic header is checked;
            // missing regional newest cannot fall back to an older value.
            let ordinal = self.unknown_ordinal;
            self.unknown_ordinal = ordinal
                .checked_add(1)
                .context("nonobject fallback ordinal overflow")?;
            self.unknown.insert(ordinal, origin);
        }
        Ok(())
    }
    fn insert(&mut self, key: Key, version: u32, observed: Observed) -> Result<()> {
        if let Some(old) = self.groups.get(&(key, version)) {
            ensure!(
                *old == observed,
                "conflicting canonical nonobject publication for {key:?} version {version}"
            );
        } else {
            self.groups.insert((key, version), observed);
        }
        Ok(())
    }
    pub(crate) fn seal(&mut self) -> Result<()> {
        if self.poisoned || self.phase != Phase::Collect {
            self.poisoned = true;
            bail!("nonobject validation collection is closed");
        }
        self.phase = Phase::CarriedPhysical;
        Ok(())
    }
    pub(crate) fn step(
        &mut self,
        reader: &GcPageReader,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        if self.poisoned || self.phase == Phase::Collect {
            self.poisoned = true;
            bail!("nonobject validation requires sealed input");
        }
        let result = self.advance(reader, budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn advance(&mut self, reader: &GcPageReader, budget: ReadBudget) -> Result<SourcePreparation> {
        let mut p = SourcePreparation::default();
        while p.work < budget.work && self.phase != Phase::Done {
            let remaining = ReadBudget {
                work: budget.work - p.work,
                bytes: budget.bytes - p.bytes,
            };
            match self.phase {
                Phase::UnknownRead | Phase::SelectedRead => {
                    let region = if self.phase == Phase::UnknownRead {
                        self.current_unknown.unwrap().region
                    } else {
                        self.current.unwrap().2.region
                    };
                    let more = reader.with_region_view(region, |view| {
                        self.record.as_mut().unwrap().step(view, remaining)
                    })?;
                    p.work += more.work;
                    p.bytes += more.bytes;
                    if more.done {
                        self.frame = self.record.take().unwrap().finish()?;
                        self.phase = if self.phase == Phase::UnknownRead {
                            Phase::UnknownResult
                        } else {
                            Phase::Payload
                        };
                    }
                    if more.work == 0 {
                        break;
                    }
                }
                #[cfg(feature = "transaction-address-offset")]
                Phase::TargetRead => {
                    let region = self.current.unwrap().2.region;
                    let more = reader.with_region_view(region, |view| {
                        self.target_record.as_mut().unwrap().step(view, remaining)
                    })?;
                    p.work += more.work;
                    p.bytes += more.bytes;
                    if more.done {
                        self.target_frame = self.target_record.take().unwrap().finish()?;
                        self.phase = Phase::TargetPrefix;
                    }
                    if more.work == 0 {
                        break;
                    }
                }
                Phase::Payload => {
                    if p.bytes == budget.bytes {
                        break;
                    }
                    p.bytes += self.payload(reader, remaining.bytes)?;
                    p.work += 1;
                }
                #[cfg(feature = "transaction-address-offset")]
                Phase::TargetPrefix => {
                    if p.bytes == budget.bytes {
                        break;
                    }
                    p.bytes += self.target_prefix(reader, remaining.bytes)?;
                    p.work += 1;
                }
                _ => {
                    self.unit(reader)?;
                    p.work += 1;
                }
            }
        }
        p.done = self.phase == Phase::Done;
        Ok(p)
    }
    fn unit(&mut self, reader: &GcPageReader) -> Result<()> {
        match self.phase {
            Phase::CarriedPhysical => {
                #[cfg(feature = "transaction-gc-offset-moving")]
                if let Some(bundle) = self.bundle.clone() {
                    if let Some(root) = bundle.physical_root_at(self.carried_at) {
                        self.physical
                            .insert((root.key, root.version), self.carried_at);
                        self.insert(
                            Key::Root(root.key),
                            root.version,
                            Observed::PhysicalRoot(self.carried_at),
                        )?;
                        self.carried_at += 1;
                        return Ok(());
                    }
                }
                self.carried_at = 0;
                self.phase = Phase::CarriedRoots;
            }
            Phase::CarriedRoots => {
                if let Some(bundle) = self.bundle.clone() {
                    if let Some(root) = bundle.root_at(self.carried_at) {
                        let key = (root.key(), root.version());
                        if !self.physical.contains_key(&key) {
                            self.insert(
                                Key::Root(key.0),
                                key.1,
                                Observed::CarriedRoot(self.carried_at),
                            )?;
                        }
                        self.carried_at += 1;
                        return Ok(());
                    }
                }
                self.carried_at = 0;
                self.phase = Phase::CarriedSizes;
            }
            Phase::CarriedSizes => {
                if let Some(bundle) = self.bundle.clone() {
                    if let Some(size) = bundle.size_at(self.carried_at) {
                        self.insert(
                            Key::Size(size.instance(), size.memory()),
                            size.version(),
                            Observed::CarriedSize(self.carried_at),
                        )?;
                        self.carried_at += 1;
                        return Ok(());
                    }
                }
                self.phase = Phase::Reduce;
            }
            Phase::Reduce => {
                if let Some(((key, version), origin)) = self.groups.pop_first() {
                    self.selected.insert(key, (version, origin));
                } else {
                    self.phase = Phase::Bases;
                }
            }
            Phase::Bases => {
                if self.region_at < reader.region_count()? {
                    self.bases.insert(self.region_at, self.block_base);
                    let blocks =
                        reader.with_region_view(self.region_at, |view| Ok(view.num_blocks()))?;
                    self.block_base = self
                        .block_base
                        .checked_add(u32::try_from(blocks)?)
                        .context("merged recovered region block base overflow")?;
                    self.region_at += 1;
                } else {
                    self.phase = Phase::Global;
                }
            }
            Phase::Global => {
                // Explicit generic-ties model GO: only REGIONAL latest
                // candidates enter this additional deterministic pair gate.
                use core::ops::Bound::{Excluded, Unbounded};
                let lower = self.generic_at.map_or(Unbounded, Excluded);
                if let Some((&key, &mut_winner)) =
                    self.regional_latest.range((lower, Unbounded)).next()
                {
                    let mut winner = mut_winner;
                    winner.data_block = winner
                        .data_block
                        .checked_add(
                            *self
                                .bases
                                .get(&key.0)
                                .context("generic winner region absent from cohort")?,
                        )
                        .context("recovered winner data block overflow")?;
                    let pair = (winner.logical_id, winner.version);
                    if let Some(previous) = self.generic_global.get(&pair) {
                        if *previous != winner {
                            if let Ok((_, object)) = unpack_object_granule_id(winner.logical_id) {
                                bail!(
                                    "duplicate committed object version {} for object id {}",
                                    winner.version,
                                    object
                                );
                            }
                            bail!(
                                "duplicate committed version {} for logical id {}",
                                winner.version,
                                winner.logical_id
                            );
                        }
                    } else {
                        self.generic_global.insert(pair, winner);
                    }
                    self.generic_at = Some(key);
                } else {
                    self.phase = Phase::Unknown;
                }
            }
            Phase::Unknown => {
                if let Some((_, origin)) = self.unknown.pop_first() {
                    self.current_unknown = Some(origin);
                    self.record = Some(RecordCursor::publication(origin, true, false));
                    self.phase = Phase::UnknownRead;
                } else {
                    self.phase = Phase::Selected;
                }
            }
            Phase::UnknownResult => {
                let origin = self.current_unknown.take().unwrap();
                if self.frame.take().is_none() {
                    let entry = origin.entry;
                    let winner = RecoveryWinner {
                        logical_id: entry.logical_id,
                        version: entry.version,
                        data_block: entry.data_block,
                        data_offset: entry.data_offset,
                    };
                    ensure!(
                        self.regional_latest.get(&(origin.region, entry.logical_id))
                            != Some(&winner),
                        "selected committed nonobject publication data generation or block kind mismatch"
                    );
                }
                self.phase = Phase::Unknown;
            }
            Phase::Selected => {
                if let Some((key, (version, observed))) = self.selected.pop_first() {
                    match observed {
                        Observed::Ordinary(origin) => {
                            if let Key::Root(root_key) = key {
                                self.start_root(root_key, version, true)?;
                            }
                            self.current = Some((key, version, origin));
                            self.offset = 0;
                            self.record = Some(RecordCursor::publication(origin, false, true));
                            self.phase = Phase::SelectedRead;
                        }
                        Observed::CarriedRoot(index) => {
                            let bundle = self
                                .bundle
                                .as_ref()
                                .context("carried root lacks selected owner")?;
                            let root = bundle
                                .root_at(index)
                                .context("selected carried root index missing")?;
                            ensure!(
                                key == Key::Root(root.key()) && version == root.version(),
                                "carried root key mismatch"
                            );
                            // The opaque selected bundle has already decoded
                            // and validated every carried ID. Reusing that proof
                            // needs no clone or scan of its variable root Vec.
                            if self.output.is_some() {
                                // Legacy recovery accepts logical carried
                                // roots. Their missing physical projection is
                                // rejected only by the post-rollback consumer.
                                #[cfg(feature = "transaction-gc-offset-moving")]
                                {
                                    self.output.as_mut().unwrap().physical_roots_available = false;
                                }
                                let root_key = root.key();
                                self.start_root(root_key, version, false)?;
                                self.copying = Some(observed);
                                self.offset = 0;
                                self.phase = Phase::CopyCarried;
                            }
                        }
                        Observed::CarriedSize(index) => {
                            let bundle = self
                                .bundle
                                .as_ref()
                                .context("carried size lacks selected owner")?;
                            let size = bundle
                                .size_at(index)
                                .context("selected carried size index missing")?;
                            ensure!(
                                key == Key::Size(size.instance(), size.memory())
                                    && version == size.version(),
                                "carried size key mismatch"
                            );
                            if let Some(output) = &mut self.output {
                                output.facts.sizes.push(RecoveredTMemorySizeWinner {
                                    owner_instance: size.instance(),
                                    memory_index: size.memory(),
                                    version,
                                    new_pages: size.pages(),
                                });
                            }
                        }
                        #[cfg(feature = "transaction-gc-offset-moving")]
                        Observed::PhysicalRoot(index) => {
                            let bundle = self
                                .bundle
                                .as_ref()
                                .context("physical root lacks selected owner")?;
                            let root = bundle
                                .physical_root_at(index)
                                .context("selected physical root index missing")?;
                            ensure!(
                                key == Key::Root(root.key) && version == root.version,
                                "carried physical root key mismatch"
                            );
                            // Selected C owns exact validated slot evidence;
                            // superseded physical targets are not reopened.
                            if self.output.is_some() {
                                let root_key = root.key;
                                self.start_root(root_key, version, true)?;
                                self.copying = Some(observed);
                                self.offset = 0;
                                self.phase = Phase::CopyCarried;
                            }
                        }
                    }
                } else {
                    self.phase = Phase::DrainRegional;
                }
            }
            Phase::CopyCarried => {
                // Exactly one owned ID or exact physical slot per charged unit.
                let bundle = self
                    .bundle
                    .as_ref()
                    .context("carried output owner missing")?;
                match self.copying.context("carried output origin missing")? {
                    Observed::CarriedRoot(index) => {
                        let root = bundle
                            .root_at(index)
                            .context("carried output root missing")?;
                        if let Some(&id) = root.roots().get(self.offset) {
                            self.output_root.as_mut().unwrap().roots.push(id);
                            self.offset += 1;
                        } else {
                            self.finish_selected();
                        }
                    }
                    #[cfg(feature = "transaction-gc-offset-moving")]
                    Observed::PhysicalRoot(index) => {
                        let root = bundle
                            .physical_root_at(index)
                            .context("carried output physical root missing")?;
                        if let Some(&slot) = root.slots.get(self.offset) {
                            use crate::runtime::transaction::persist::direct_address::{
                                DirectObjectValue, decode_direct_root_slot,
                            };
                            if let DirectObjectValue::Reference {
                                identity: Some(id), ..
                            } = decode_direct_root_slot(&slot)?
                            {
                                self.output_root
                                    .as_mut()
                                    .unwrap()
                                    .roots
                                    .push(id.object_index);
                            }
                            self.output_physical.as_mut().unwrap().slots.push(slot);
                            self.offset += 1;
                        } else {
                            self.finish_selected();
                        }
                    }
                    _ => bail!("invalid carried output origin"),
                }
            }
            Phase::DrainRegional => {
                if let Some((&region, builder)) = self.regional.first_key_value() {
                    let _ = builder;
                    if !self.regional.get_mut(&region).unwrap().discard_one()? {
                        self.regional.pop_first();
                    }
                } else {
                    self.phase = Phase::DrainLatest;
                }
            }
            Phase::DrainLatest => {
                if self.regional_latest.pop_first().is_none() {
                    self.phase = Phase::DrainGlobal;
                }
            }
            Phase::DrainGlobal => {
                if self.generic_global.pop_first().is_none() {
                    self.phase = Phase::DrainBases;
                }
            }
            Phase::DrainBases => {
                if self.bases.pop_first().is_none() {
                    self.phase = Phase::DrainPhysical;
                }
            }
            Phase::DrainPhysical => {
                if self.physical.pop_first().is_none() {
                    self.phase = Phase::Done;
                }
            }
            _ => bail!("nonobject validation phase requires its subcursor"),
        }
        Ok(())
    }
    fn payload(&mut self, reader: &GcPageReader, budget: u64) -> Result<u64> {
        let (key, version, origin) = self.current.unwrap();
        let frame = self
            .frame
            .as_ref()
            .context("selected nonobject frame missing")?;
        ensure!(
            frame.header.logical_id == origin.entry.logical_id && frame.header.version == version,
            "selected nonobject header identity mismatch"
        );
        match key {
            Key::Size(owner, memory) => {
                ensure!(
                    frame.header.kind == PackedGranuleDomain::TMemorySize as u16,
                    "recovered tmemory size kind does not match log winner"
                );
                ensure!(
                    frame.payload_len == 8,
                    "recovered tmemory size payload must be exactly 8 bytes"
                );
                ensure!(
                    unpack_tmemory_size_logical_id(frame.header.logical_id)? == (owner, memory),
                    "selected size normalized key mismatch"
                );
                let (n, bytes) = reader.with_region_view(origin.region, |view| {
                    frame.part(view, 0, 8, &mut self.scratch, budget)
                })?;
                if let Some(bytes) = bytes {
                    let pages = u64::from_le_bytes(bytes.try_into().unwrap());
                    if let Some(output) = &mut self.output {
                        output.facts.sizes.push(RecoveredTMemorySizeWinner {
                            owner_instance: owner,
                            memory_index: memory,
                            version,
                            new_pages: pages,
                        });
                    }
                    self.finish_selected();
                }
                Ok(n)
            }
            Key::Root(root_key) => {
                let domain = packed_granule_domain(origin.entry.logical_id)?;
                ensure!(
                    frame.header.kind == domain as u16,
                    "recovered root publication kind does not match granule domain"
                );
                ensure!(
                    persistent_root_key_from_logical_id(frame.header.logical_id)? == Some(root_key),
                    "selected root normalized key mismatch"
                );
                ensure!(
                    !matches!(root_key, PersistentRootKey::Global { .. })
                        || frame.payload_len == ROOT_OBJECT_REF_BYTES,
                    "global root payload must contain exactly one nullable reference"
                );
                ensure!(
                    frame.payload_len % ROOT_OBJECT_REF_BYTES == 0,
                    "root object reference payload has invalid slot framing"
                );
                if self.offset == frame.payload_len {
                    self.finish_selected();
                    return Ok(0);
                }
                let (n, slot) = reader.with_region_view(origin.region, |view| {
                    frame.part(
                        view,
                        self.offset,
                        ROOT_OBJECT_REF_BYTES,
                        &mut self.scratch,
                        budget,
                    )
                })?;
                if let Some(slot) = slot {
                    #[cfg(not(feature = "transaction-address-offset"))]
                    {
                        let raw = u64::from_le_bytes(slot.try_into().unwrap());
                        ensure!(
                            raw.checked_sub(1).is_none_or(|id| id < 1u64 << 60),
                            "root object ID exceeds persistent namespace"
                        );
                        if let Some(root) = &mut self.output_root {
                            if let Some(id) = raw.checked_sub(1) {
                                root.roots.push(id);
                            }
                        }
                        self.offset += ROOT_OBJECT_REF_BYTES;
                    }
                    #[cfg(feature = "transaction-address-offset")]
                    {
                        use crate::runtime::transaction::direct_address::DirectRef;
                        use crate::runtime::transaction::persist::direct_address::{
                            DirectObjectValue, decode_direct_root_slot,
                        };
                        if let DirectObjectValue::Reference {
                            reference: DirectRef::Persistent(reference),
                            identity: Some(identity),
                        } = decode_direct_root_slot(&slot)?
                        {
                            self.direct = Some(DirectSlot {
                                identity,
                                reference,
                                #[cfg(feature = "transaction-gc-offset-moving")]
                                bytes: slot.as_slice().try_into().unwrap(),
                            });
                            self.target_record = Some(RecordCursor::direct(
                                origin.publication.final_lp.incarnation,
                                reference,
                            )?);
                            self.phase = Phase::TargetRead;
                        } else {
                            #[cfg(feature = "transaction-gc-offset-moving")]
                            if let Some(root) = &mut self.output_physical {
                                root.slots.push(slot.as_slice().try_into().unwrap());
                            }
                            self.offset += ROOT_OBJECT_REF_BYTES;
                        }
                    }
                }
                Ok(n)
            }
        }
    }
    #[cfg(feature = "transaction-address-offset")]
    fn target_prefix(&mut self, reader: &GcPageReader, budget: u64) -> Result<u64> {
        let region = self.current.unwrap().2.region;
        let frame = self
            .target_frame
            .as_ref()
            .context("direct root target frame missing")?;
        unpack_object_granule_id(frame.header.logical_id)?;
        ensure!(
            frame.payload_len >= size_of::<TxObjectHeader>(),
            "transaction object header prefix is shorter than expected"
        );
        let (n, bytes) = reader.with_region_view(region, |view| {
            frame.part(
                view,
                0,
                size_of::<TxObjectHeader>(),
                &mut self.scratch,
                budget,
            )
        })?;
        if let Some(bytes) = bytes {
            let inner = TxObjectHeader::read_from_prefix(&bytes)?;
            let slot = self.direct.take().unwrap();
            let _ = slot.reference;
            validate_direct_root_object(slot.identity, frame.header, inner, frame.payload_len)?;
            if let Some(root) = &mut self.output_root {
                root.roots.push(slot.identity.object_index);
            }
            #[cfg(feature = "transaction-gc-offset-moving")]
            if let Some(root) = &mut self.output_physical {
                root.slots.push(slot.bytes);
            }
            self.target_frame = None;
            self.offset += ROOT_OBJECT_REF_BYTES;
            self.phase = Phase::Payload;
        }
        Ok(n)
    }
    fn start_root(&mut self, key: PersistentRootKey, version: u32, physical: bool) -> Result<()> {
        if self.output.is_none() {
            return Ok(());
        }
        self.output_root = Some(RecoveredNonobjectRoot {
            logical_id: persistent_root_logical_id(key)?,
            key,
            version,
            roots: Vec::new(),
        });
        #[cfg(feature = "transaction-gc-offset-moving")]
        if physical {
            self.output_physical = Some(
                crate::runtime::transaction::persist::direct_move::DirectMoveRoot {
                    key,
                    version,
                    slots: Vec::new(),
                },
            );
        }
        #[cfg(not(feature = "transaction-gc-offset-moving"))]
        let _ = physical;
        Ok(())
    }
    fn finish_selected(&mut self) {
        if let Some(root) = self.output_root.take() {
            self.output.as_mut().unwrap().facts.roots.push(root);
        }
        #[cfg(feature = "transaction-gc-offset-moving")]
        if let Some(root) = self.output_physical.take() {
            self.output.as_mut().unwrap().physical_roots.push(root);
        }
        self.copying = None;
        self.current = None;
        self.frame = None;
        self.phase = Phase::Selected;
    }
    pub(crate) fn finish(self) -> Result<()> {
        ensure!(
            !self.poisoned && self.phase == Phase::Done,
            "nonobject validation incomplete or failed"
        );
        Ok(())
    }
    /// O(1) ownership transfer; all variable decoding/copying preceded Done.
    pub(crate) fn finish_facts(mut self) -> Result<ValidatedNonobjectFacts> {
        ensure!(
            !self.poisoned && self.phase == Phase::Done,
            "nonobject validation incomplete or failed"
        );
        self.output
            .take()
            .context("nonobject facts were not requested")
    }
}
