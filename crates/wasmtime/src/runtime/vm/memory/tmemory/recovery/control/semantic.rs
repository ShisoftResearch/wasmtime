//! Selected control metadata authority. No writer, retirement, or recovery
//! activation lives here. Constructors read the committed seal themselves.
//! Layout and PGC authority stay pinned; full completed-epoch replacement and
//! control/PGC rollover are still required. Nonmoving selected preparation is
//! cooperative with resident collections. Synchronous callers drain the same
//! private closure; moving graph/rebind staging remains a qualification gap.
//! Bootstrap uses a log-only metadata pass to select the committed head before
//! any data-header inventory. After selected envelope/carrier validation, a
//! separate complete physical inventory establishes semantic replay inputs.
use super::super::committed_scan::{
    CertifiedReplayCursorBuilder, CommittedScanEvent, CommittedStreamCursor, ScanStatus,
};
use super::attempts::ControlAttemptCursor;
use super::carriers::CarrierScanCursor;
pub(crate) use super::certified_start::CertifiedPrefixStart;
use super::inventory::{PhysicalInventory, PhysicalStream};
use super::*;
#[cfg(feature = "transaction-gc-offset-moving")]
mod direct_move;
mod empty_pgc;
mod forget;
pub(in crate::runtime::vm::memory::tmemory::recovery) mod selection;
mod v4;
use crate::runtime::transaction::PersistentRootKey;
use crate::runtime::transaction::persist::gc_control::*;
use crate::runtime::transaction::persist::{GcCopyCertificate, GcCopyOriginIndex, GcPageReader};
use crate::runtime::transaction::{GC_COPY_STREAM, GC_RELOCATION_STREAM, PAGED_GC_STREAM};
#[cfg(feature = "transaction-gc-offset-moving")]
pub(crate) use direct_move::{CarriedMovingWitness, CarriedTraceRebind};
pub(crate) use forget::StreamForgettingWitness;
pub(crate) use selection::{ControlSelection, SelectedControlCursor, SelectedReplayPreparation};
use v4::{origin_before, validate_endpoint_transition};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CarriedCopyWitness {
    certificate: GcCopyCertificate,
    batch: ControlBatchId,
}
impl CarriedCopyWitness {
    pub(crate) fn certificate(&self) -> &GcCopyCertificate {
        &self.certificate
    }
    pub(crate) fn batch(&self) -> ControlBatchId {
        self.batch
    }
}
#[derive(Debug)]
pub(crate) struct CarriedRootFact {
    key: PersistentRootKey,
    version: u32,
    roots: Vec<u64>,
}
impl CarriedRootFact {
    pub(crate) fn key(&self) -> PersistentRootKey {
        self.key
    }
    pub(crate) fn version(&self) -> u32 {
        self.version
    }
    pub(crate) fn roots(&self) -> &[u64] {
        &self.roots
    }
}
#[derive(Debug)]
pub(crate) struct CarriedSizeFact {
    instance: Option<u32>,
    memory: u32,
    version: u32,
    pages: u64,
}
impl CarriedSizeFact {
    pub(crate) fn instance(&self) -> Option<u32> {
        self.instance
    }
    pub(crate) fn memory(&self) -> u32 {
        self.memory
    }
    pub(crate) fn version(&self) -> u32 {
        self.version
    }
    pub(crate) fn pages(&self) -> u64 {
        self.pages
    }
}
/// Classification only, never authority to fabricate a stream receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StreamReplayKind {
    Known,
    BornUntrimmed,
    Discharged,
    Maintenance,
}

#[derive(Debug)]
enum ReplayEvidence {
    Known {
        captured_index: usize,
        start: Option<CertifiedStreamStart>,
    },
    BornUntrimmed,
}

/// Borrowed selected-bundle membership. No constructor, Clone, or raw start
/// conversion is exposed. The bundle owns the actual physical index.
#[derive(Debug)]
pub(crate) struct SelectedStreamReplay {
    scope: ControlScope,
    stream: u32,
    batch: ControlBatchId,
    evidence: ReplayEvidence,
    log_entry_counts: Vec<u32>,
    kind: StreamReplayKind,
    baseline_commits: u64,
}
impl SelectedStreamReplay {
    pub(crate) fn scope(&self) -> ControlScope {
        self.scope
    }
    pub(crate) fn stream(&self) -> u32 {
        self.stream
    }
    pub(crate) fn batch(&self) -> ControlBatchId {
        self.batch
    }
    pub(crate) fn kind(&self) -> StreamReplayKind {
        self.kind
    }

    /// Prepare a replay start from an already complete selected snapshot.
    /// The caller preserves that snapshot's source stamp and physical pin
    /// through every preparation/replay slice. It must discard this state
    /// before reading again if either changes.
    pub(crate) fn preparation_builder(
        &self,
        bundle: &ValidatedControlBundle,
    ) -> Result<SelectedReplayPreparation> {
        ensure!(
            !self.is_discharged()
                && self.batch == bundle.id()
                && bundle
                    .replay_stream(self.scope, self.stream)?
                    .is_some_and(|owned| core::ptr::eq(owned, self)),
            "replay preparation belongs to another selected bundle"
        );
        ensure!(
            namespace(self.stream)? == Namespace::Eligible,
            "maintenance observation is not replay cut authority"
        );
        match self.evidence {
            ReplayEvidence::Known {
                start: Some(start), ..
            } => Ok(SelectedReplayPreparation::certified(
                CertifiedReplayCursorBuilder::from_start(start, self.scope.region),
            )),
            ReplayEvidence::Known { start: None, .. } | ReplayEvidence::BornUntrimmed => {
                // Complete bundle construction already validated this stream's
                // physical snapshot and untrimmed start. Repeating those scans
                // is unnecessary while the enclosing snapshot remains current.
                Ok(SelectedReplayPreparation::untrimmed(
                    CommittedStreamCursor::new(
                        super::super::super::durable_log::StorageIncarnation {
                            high: self.scope.incarnation_high,
                            low: self.scope.incarnation_low,
                        },
                        self.stream,
                    ),
                ))
            }
        }
    }
    /// Prepare maintenance replay from this complete selected snapshot. As with
    /// application preparation, the caller must retain its pin and revalidate
    /// the source stamp before each step and before using the result.
    pub(crate) fn maintenance_preparation_builder(
        &self,
        bundle: &ValidatedControlBundle,
    ) -> Result<SelectedReplayPreparation> {
        ensure!(
            self.stream == PAGED_GC_STREAM
                && self.batch == bundle.id()
                && bundle
                    .replay_stream(self.scope, self.stream)?
                    .is_some_and(|owned| core::ptr::eq(owned, self)),
            "maintenance replay preparation belongs to another selected bundle"
        );
        if bundle
            .maintenance_prefix(self.scope, self.stream)?
            .is_some()
        {
            Ok(SelectedReplayPreparation::certified(
                CertifiedReplayCursorBuilder::from_prefix(
                    CertifiedPrefixStart::from_bundle(bundle, self.scope, self.stream)?,
                    self.scope.region,
                ),
            ))
        } else {
            Ok(SelectedReplayPreparation::untrimmed(
                CommittedStreamCursor::new(
                    super::super::super::durable_log::StorageIncarnation {
                        high: self.scope.incarnation_high,
                        low: self.scope.incarnation_low,
                    },
                    self.stream,
                ),
            ))
        }
    }
    /// Uses ONLY the selected bundle's authenticated physical index. Callers
    /// keep the whole recovery session stable, and validate any independently
    /// supplied fresh inventory once with `bundle.validate_inventory`.
    pub(crate) fn cursor(
        &self,
        bundle: &ValidatedControlBundle,
        view: &BlockRegionBackendView<'_>,
    ) -> Result<CommittedStreamCursor> {
        ensure!(
            !self.is_discharged(),
            "abandoned stream requires discharged replay, not a commit cursor"
        );
        ensure!(
            self.batch == bundle.id()
                && bundle
                    .replay_stream(self.scope, self.stream)?
                    .is_some_and(|owned| core::ptr::eq(owned, self)),
            "replay plan belongs to another selected bundle"
        );
        ensure!(
            namespace(self.stream)? == Namespace::Eligible,
            "maintenance observation is not replay cut authority"
        );
        let incarnation = view.storage_incarnation()?;
        ensure!(
            incarnation.high == self.scope.incarnation_high
                && incarnation.low == self.scope.incarnation_low,
            "replay plan storage incarnation mismatch"
        );
        let inventory = bundle.inventory(self.scope)?;
        let empty = PhysicalStream::default();
        let physical = inventory.streams.get(&self.stream).unwrap_or(&empty);
        self.validate_log_snapshot(view, physical)?;
        match self.evidence {
            ReplayEvidence::Known {
                captured_index,
                start,
            } => {
                let captured = &bundle.contract.streams[captured_index];
                if let Some(start) = start {
                    CommittedStreamCursor::from_certified_start(
                        view,
                        self.scope.region,
                        physical,
                        &start,
                    )
                } else {
                    bundle.validate_stream(view, captured, physical)?;
                    Ok(CommittedStreamCursor::new(incarnation, self.stream))
                }
            }
            ReplayEvidence::BornUntrimmed => {
                ensure!(
                    inventory.streams.contains_key(&self.stream)
                        && closed_cuts::is_application_log_stream(self.stream)
                        && self.stream >= bundle.birth_floor(),
                    "invalid untrimmed birth replay plan"
                );
                validate_untrimmed(physical)?;
                Ok(CommittedStreamCursor::new(incarnation, self.stream))
            }
        }
    }
    fn validate_log_snapshot(
        &self,
        view: &BlockRegionBackendView<'_>,
        physical: &PhysicalStream,
    ) -> Result<()> {
        ensure!(
            physical.logs.len() == self.log_entry_counts.len(),
            "replay log snapshot changed"
        );
        for (log, &count) in physical.logs.iter().zip(&self.log_entry_counts) {
            let meta = view.block_meta(log.block)?;
            let header = view.log_block_header(log.block)?;
            ensure!(
                meta.is_active_or_sealed()?
                    && meta.kind()? == BlockKind::Log
                    && meta.chunk_start == log.block
                    && meta.chunk_blocks == 1
                    && meta.owner_thread == self.stream
                    && meta.generation == log.generation
                    && header.magic == LOG_BLOCK_MAGIC
                    && header.stream_id == self.stream
                    && header.block_seq == log.sequence
                    && header.entry_count == count,
                "replay log identity or entry count changed after selection"
            );
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct ValidatedControlBundle {
    envelope: ControlEnvelope,
    contract: CaptureContract,
    floors: BTreeMap<ControlScope, ControlFloors>,
    inventories: BTreeMap<ControlScope, Arc<PhysicalInventory>>,
    replay_streams: BTreeMap<(ControlScope, u32), SelectedStreamReplay>,
    copies: Vec<CarriedCopyWitness>,
    #[cfg(feature = "transaction-address-offset")]
    chain_members: Vec<crate::runtime::transaction::persist::gc_control::ChainMember>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    moves: Vec<CarriedMovingWitness>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    trace_rebind: Option<CarriedTraceRebind>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    moving_epoch: Option<crate::runtime::transaction::persist::direct_move::DirectMoveEpoch>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    physical_roots: Vec<crate::runtime::transaction::persist::direct_move::DirectMoveRoot>,
    roots: Vec<CarriedRootFact>,
    sizes: Vec<CarriedSizeFact>,
    selected_seal: ControlSeal,
    selected_carriers: Vec<super::attempts::AttemptEntry>,
}
impl ValidatedControlBundle {
    /// Exact membership authority carried by this selected seal. Consumers
    /// still validate physical generation, immutable hash and metadata before
    /// admitting a node; an aborted member never gains payload visibility.
    #[cfg(feature = "transaction-address-offset")]
    pub(crate) fn chain_members(
        &self,
    ) -> impl Iterator<Item = &crate::runtime::transaction::persist::gc_control::ChainMember> {
        self.chain_members.iter()
    }
    #[cfg(feature = "transaction-address-offset")]
    fn validate_chain_members(&self) -> Result<()> {
        use crate::runtime::transaction::direct_address::PersistentDirectRef;
        use crate::runtime::vm::block_region::BLOCK_SIZE;
        let mut physical = BTreeMap::new();
        let mut publications = BTreeMap::new();
        for member in &self.chain_members {
            member.validate()?;
            let r = member.reference;
            let scope = ControlScope {
                incarnation_high: r.incarnation_high,
                incarnation_low: r.incarnation_low,
                region: r.region,
            };
            let floor = self
                .floors
                .get(&scope)
                .context("chain member has a foreign scope")?;
            ensure!(
                r.object < floor.next_object_id,
                "chain member exceeds allocation frontier"
            );
            let raw = PersistentDirectRef::new(
                u64::from(r.block) * BLOCK_SIZE as u64 + u64::from(r.offset),
                r.generation,
            )?
            .as_raw();
            ensure!(
                physical.insert(raw, member).is_none(),
                "duplicate selected chain member"
            );
            let decision = (member.committed, member.timestamp);
            ensure!(
                publications
                    .insert(member.publication, decision)
                    .is_none_or(|old| old == decision),
                "selected chain members disagree on publication outcome or stamp"
            );
        }
        let mut successors = BTreeMap::new();
        let mut roots = BTreeMap::new();
        let mut live_members = 0;
        for (&raw, member) in &physical {
            if !member.current_chain {
                continue;
            }
            live_members += 1;
            if member.predecessor == 0 {
                ensure!(
                    roots.insert(member.reference.object, raw).is_none(),
                    "selected chain inventory has multiple live roots"
                );
            } else {
                let previous = physical
                    .get(&member.predecessor)
                    .context("selected chain inventory omits a predecessor")?;
                ensure!(
                    previous.current_chain
                        && previous.reference.object == member.reference.object
                        && previous.reference.layout == member.reference.layout,
                    "selected predecessor changes identity, shape, or role"
                );
                // Aborted reservations may reuse logical versions and stamps.
                // Closure and acyclicity follow physical edges, not those scalars.
                ensure!(
                    successors.insert(member.predecessor, raw).is_none(),
                    "selected chain inventory forks a predecessor"
                );
            }
        }
        let mut visited = BTreeSet::new();
        for &root in roots.values() {
            let mut raw = root;
            loop {
                ensure!(visited.insert(raw), "selected chain inventory has a cycle");
                let Some(&next) = successors.get(&raw) else {
                    break;
                };
                raw = next;
            }
        }
        ensure!(
            visited.len() == live_members,
            "selected chain inventory has a disconnected cycle"
        );
        let require = |reference, stream, transaction, current_chain| -> Result<()> {
            let r: crate::runtime::transaction::persist::GcObjectRecordRef = reference;
            let raw = PersistentDirectRef::new(
                u64::from(r.block) * BLOCK_SIZE as u64 + u64::from(r.offset),
                r.generation,
            )?
            .as_raw();
            let member = physical
                .get(&raw)
                .context("selected object certificate lacks chain membership")?;
            ensure!(
                member.reference == r
                    && member.committed
                    && member.publication.stream == stream
                    && member.publication.transaction == transaction
                    && member.current_chain == current_chain,
                "selected object certificate differs from chain membership"
            );
            Ok(())
        };
        // An explicitly empty inventory is valid only for an empty object
        // authority set. Envelope class counts/hash bind the empty list too.
        for witness in &self.copies {
            let certificate = witness.certificate();
            require(
                certificate.replacement,
                certificate.origin.stream,
                certificate.origin.txid,
                true,
            )?;
        }
        #[cfg(feature = "transaction-gc-offset-moving")]
        for witness in &self.moves {
            let record = witness.record();
            require(
                record.replacement,
                record.authority.publication().stream,
                record.authority.publication().transaction,
                record.roles & crate::runtime::transaction::persist::direct_move::MOVE_CURRENT != 0,
            )?;
        }
        Ok(())
    }

    pub(crate) fn selected_seal(&self) -> ControlSeal {
        self.selected_seal
    }

    /// Observation-only selected control closure. Each tuple identifies the
    /// publisher region, exact committed LP, and its data record pointer.
    /// This exposes existing selection; it grants no new recovery authority.
    /// Callers expand the data pointer through stable block metadata to obtain
    /// the complete data chunk extent, retaining the entry's data generation.
    #[cfg(test)]
    pub(crate) fn protection_refs_for_test(&self) -> Vec<(u32, ReplayPosition, TxLogEntry)> {
        let region = self.envelope.id.scope.region;
        core::iter::once((
            region,
            self.selected_seal.position,
            self.selected_seal.entry,
        ))
        .chain(
            self.selected_carriers
                .iter()
                .map(|carrier| (region, carrier.position, carrier.entry)),
        )
        .collect()
    }

    /// The caller keeps all mapped views stable for this entire operation.
    /// No decoded envelope or caller boolean can construct this type.
    pub(crate) fn read_selected(
        reader: &GcPageReader,
        publisher_region: u32,
    ) -> Result<Option<Self>> {
        #[cfg(not(feature = "transaction-gc-offset-moving"))]
        {
            selection::read_selected(reader, publisher_region)
        }
        #[cfg(feature = "transaction-gc-offset-moving")]
        {
            Self::read_selected_legacy(reader, publisher_region)
        }
    }

    // Stable semantic oracle for differential tests; moving mode retains this
    // implementation until graph/rebind body readers are cooperatively staged.
    #[cfg(any(test, feature = "transaction-gc-offset-moving"))]
    fn read_selected_legacy(reader: &GcPageReader, publisher_region: u32) -> Result<Option<Self>> {
        let selected = reader.with_region_view(publisher_region, |view| {
            // Log-only bootstrap: unrelated data headers must not influence
            // which committed head is selected. This is a distinct pass from
            // the complete semantic inventories below.
            let inventory = super::attempts::inventory(view, publisher_region)?;
            let mut attempts = ControlAttemptCursor::default();
            while !attempts.step(view, &inventory, 256)? {}
            let attempts = attempts.finish()?;
            let mut scan = ControlSealCursor::from_attempts(Arc::clone(&attempts));
            while !scan.step(view, publisher_region, 256)? {}
            let Some(seal) = scan.latest()? else {
                return Ok(None);
            };
            let envelope = seal.read_envelope(view, publisher_region)?;
            let mut carriers =
                CarrierScanCursor::from_attempts(envelope.clone(), Arc::clone(&attempts))?;
            while !carriers.step(view, publisher_region, 256)? {}
            let records = carriers.finish()?;
            let selected_carriers = attempts
                .entries(super::attempts::AttemptStream::Carrier)
                .iter()
                .filter(|a| a.entry.tx_meta & 1 != 0 && a.entry.logical_id == envelope.id.nonce)
                .copied()
                .collect();
            Ok(Some((envelope, records, seal, selected_carriers)))
        })?;
        let Some((envelope, records, selected_seal, selected_carriers)) = selected else {
            return Ok(None);
        };
        let mut contract = None;
        let mut floors = BTreeMap::new();
        let mut certificates = Vec::new();
        #[cfg(feature = "transaction-address-offset")]
        let mut chain_members = Vec::new();
        #[cfg(feature = "transaction-gc-offset-moving")]
        let (mut moves, mut physical_roots, mut moving_epoch) = (Vec::new(), Vec::new(), None);
        #[cfg(feature = "transaction-gc-offset-moving")]
        let mut trace_rebind = None;
        let mut roots = Vec::new();
        let mut sizes = Vec::new();
        for record in records {
            let root_key = record.payload.root_key()?;
            match record.payload {
                #[cfg(feature = "transaction-address-offset")]
                ControlPayload::ChainMember(member) => chain_members.push(member),
                #[cfg(feature = "transaction-gc-offset-moving")]
                ControlPayload::TraceRebind(trace) => {
                    ensure!(
                        trace_rebind.replace(trace).is_none(),
                        "duplicate trace rebind"
                    );
                }
                #[cfg(feature = "transaction-gc-offset-moving")]
                ControlPayload::Move(record) => moves.push(record),
                #[cfg(feature = "transaction-gc-offset-moving")]
                ControlPayload::PhysicalRoot(root) => {
                    roots.push(CarriedRootFact {
                        key: root.key,
                        version: root.version,
                        roots: root.object_ids()?,
                    });
                    physical_roots.push(root);
                }
                #[cfg(feature = "transaction-gc-offset-moving")]
                ControlPayload::MovingEpoch(epoch) => {
                    ensure!(
                        moving_epoch.replace(epoch).is_none(),
                        "duplicate moving epoch"
                    );
                }
                ControlPayload::CaptureContract(c) => {
                    ensure!(contract.replace(c).is_none(), "duplicate capture contract");
                }
                ControlPayload::Floors(f) => {
                    ensure!(
                        floors.insert(f.scope, f).is_none(),
                        "duplicate scoped floors"
                    );
                }
                ControlPayload::Copy(bytes) => {
                    certificates.push(GcCopyCertificate::decode(&bytes)?)
                }
                ControlPayload::Global {
                    version,
                    roots: values,
                    ..
                }
                | ControlPayload::Table {
                    version,
                    roots: values,
                    ..
                } => roots.push(CarriedRootFact {
                    key: root_key.context("carried root key missing")?,
                    version,
                    roots: values,
                }),
                ControlPayload::Size {
                    instance,
                    memory,
                    version,
                    pages,
                } => sizes.push(CarriedSizeFact {
                    instance,
                    memory,
                    version,
                    pages,
                }),
                // The closure accumulator already checked exact equality with
                // the inventory, including both data floors.
                ControlPayload::Cut(_) => {}
            }
        }
        let contract = contract.context("selected control has no complete capture contract")?;
        ensure!(
            contract.regions.len() == usize::try_from(reader.region_count()?)?,
            "capture mapped region count mismatch"
        );
        ensure!(
            floors.len() == contract.regions.len(),
            "capture floors do not cover mapped scopes"
        );
        // Only now inspect all data/log allocation headers. Bootstrap and
        // semantic inventory are intentionally two physical metadata passes;
        // the log-only bootstrap index is not a complete replay inventory.
        let mut inventories = BTreeMap::new();
        for region in 0..reader.region_count()? {
            let inventory =
                reader.with_region_view(region, |view| PhysicalInventory::scan(view, region))?;
            ensure!(
                contract.regions[region as usize] == inventory.scope,
                "capture mapped region identity mismatch"
            );
            ensure!(
                floors.contains_key(&inventory.scope),
                "capture scope has no floors"
            );
            inventories.insert(inventory.scope, Arc::new(inventory));
        }
        // Check namespace policy even for currently absent captured streams.
        for stream in &contract.streams {
            namespace(stream.stream)?;
        }
        let mut bundle = Self {
            selected_seal,
            selected_carriers,
            envelope,
            contract,
            floors,
            inventories,
            replay_streams: BTreeMap::new(),
            copies: Vec::new(),
            #[cfg(feature = "transaction-address-offset")]
            chain_members,
            #[cfg(feature = "transaction-gc-offset-moving")]
            moves: Vec::new(),
            #[cfg(feature = "transaction-gc-offset-moving")]
            trace_rebind: None,
            #[cfg(feature = "transaction-gc-offset-moving")]
            moving_epoch,
            #[cfg(feature = "transaction-gc-offset-moving")]
            physical_roots,
            roots,
            sizes,
        };
        bundle.validate_floor_bounds(&certificates)?;
        bundle.build_replay_streams(reader)?;
        bundle.validate_current_authority(reader)?;
        // Build canonical groups before exposing a witness. Copies with the
        // same object/version must preserve one global origin and kind.
        certificates.sort_by_key(|c| (c.expected.region, c.serial));
        let mut provenance = GcCopyOriginIndex::new();
        let mut canonical = BTreeMap::new();
        for certificate in &certificates {
            let scope = ref_scope(certificate.origin.initial);
            ensure!(
                bundle.floors.contains_key(&scope),
                "carried copy storage scope is not mapped"
            );
            ensure!(
                closed_cuts::is_application_log_stream(certificate.origin.stream),
                "carried copy origin is not an application stream"
            );
            ensure!(
                bundle
                    .replay_stream(scope, certificate.origin.stream)?
                    .is_some(),
                "carried copy origin stream is not inventoried"
            );
            let key = (
                certificate.origin.initial.object,
                certificate.origin.initial.version,
            );
            if let Some(previous) = canonical.insert(key, (certificate.origin, certificate.kind)) {
                ensure!(
                    previous == (certificate.origin, certificate.kind),
                    "conflicting global carried copy origin"
                );
            }
            provenance.admit_committed(*certificate)?;
        }
        // Compare actual uncovered ordinary evidence with certificate origins.
        // Covered LPs may be gone; no original or replacement body is read.
        let mut ordinary = BTreeMap::new();
        for inventory in bundle.inventories.values() {
            reader.with_region_view(inventory.scope.region, |view| {
                for plan in bundle
                    .replay_streams()
                    .filter(|plan| plan.scope() == inventory.scope)
                {
                    if !closed_cuts::is_application_log_stream(plan.stream()) {
                        continue;
                    }
                    let empty = PhysicalStream::default();
                    let physical = inventory.streams.get(&plan.stream()).unwrap_or(&empty);
                    plan.validate_selected(&bundle, view)?;
                    if plan.is_discharged() {
                        continue;
                    }
                    let mut cursor = plan.cursor(&bundle, view)?;
                    loop {
                        let progress = cursor.step(view, physical, 256, &mut |event| {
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
                                            region: inventory.scope.region,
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
                        })?;
                        match progress.status {
                            ScanStatus::More => {}
                            ScanStatus::Exhausted | ScanStatus::AwaitingCommit => break,
                        }
                    }
                }
                Ok(())
            })?;
        }
        let mut selected_copies = BTreeMap::new();
        for certificate in certificates {
            let key = (
                certificate.origin.initial.object,
                certificate.origin.initial.version,
            );
            if let Some(raw) = ordinary.get(&key) {
                ensure!(
                    raw.bind(certificate.origin.initial, certificate.kind)? == certificate.origin,
                    "carried copy conflicts with ordinary origin"
                );
            } else {
                ensure!(
                    bundle.covers_origin(&certificate)?,
                    "carried copy has neither covered nor retained ordinary origin"
                );
            }
            selected_copies.insert(key, certificate);
        }
        bundle.copies = selected_copies
            .into_values()
            .map(|certificate| CarriedCopyWitness {
                certificate,
                batch: bundle.envelope.id,
            })
            .collect();
        #[cfg(feature = "transaction-gc-offset-moving")]
        bundle.validate_moving(reader, moves, &ordinary)?;
        #[cfg(feature = "transaction-gc-offset-moving")]
        bundle.validate_trace_rebind(reader, trace_rebind)?;
        #[cfg(feature = "transaction-address-offset")]
        bundle.validate_chain_members()?;
        Ok(Some(bundle))
    }
    /// Selected global birth fence. Its completeness over issued/unused leases
    /// is a writer obligation, not something reconstructed from physical maxima.
    pub(crate) fn birth_floor(&self) -> u32 {
        self.floors
            .values()
            .map(|f| f.next_stream_id)
            .max()
            .unwrap_or(0)
    }
    pub(crate) fn inventory(&self, scope: ControlScope) -> Result<&PhysicalInventory> {
        self.inventories
            .get(&scope)
            .map(Arc::as_ref)
            .context("scope absent from selected control authority")
    }
    pub(crate) fn copy_at(&self, ordinal: usize) -> Option<&CarriedCopyWitness> {
        self.copies.get(ordinal)
    }
    pub(crate) fn root_at(&self, ordinal: usize) -> Option<&CarriedRootFact> {
        self.roots.get(ordinal)
    }
    pub(crate) fn size_at(&self, ordinal: usize) -> Option<&CarriedSizeFact> {
        self.sizes.get(ordinal)
    }
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(crate) fn physical_root_at(
        &self,
        ordinal: usize,
    ) -> Option<&crate::runtime::transaction::persist::direct_move::DirectMoveRoot> {
        self.physical_roots.get(ordinal)
    }
    pub(crate) fn floor(&self, scope: ControlScope) -> Option<&ControlFloors> {
        self.floors.get(&scope)
    }
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(crate) fn move_at(&self, ordinal: usize) -> Option<&CarriedMovingWitness> {
        self.moves.get(ordinal)
    }
    pub(crate) fn replay_streams(&self) -> impl Iterator<Item = &SelectedStreamReplay> {
        self.replay_streams.values()
    }
    /// None is absence in an authenticated scope, never raw birth authority.
    pub(crate) fn replay_stream(
        &self,
        scope: ControlScope,
        stream: u32,
    ) -> Result<Option<&SelectedStreamReplay>> {
        self.inventory(scope)?;
        Ok(self.replay_streams.get(&(scope, stream)))
    }
    /// Compare a caller's independent inventory with the selected snapshot,
    /// without copying it or silently missing newly allocated blocks/streams.
    pub(crate) fn validate_inventory(
        &self,
        view: &BlockRegionBackendView<'_>,
        supplied: &PhysicalInventory,
    ) -> Result<()> {
        let expected = self.inventory(supplied.scope)?;
        let inc = view.storage_incarnation()?;
        ensure!(
            inc.high == supplied.scope.incarnation_high
                && inc.low == supplied.scope.incarnation_low,
            "inventory view storage incarnation mismatch"
        );
        ensure!(
            expected.streams.len() == supplied.streams.len(),
            "physical stream inventory changed after selection"
        );
        for (&stream, physical) in &expected.streams {
            let actual = supplied
                .streams
                .get(&stream)
                .context("physical stream inventory changed after selection")?;
            ensure!(
                same_physical_stream(physical, actual),
                "physical stream index changed after selection"
            );
            self.replay_streams
                .get(&(supplied.scope, stream))
                .context("selected physical stream lacks replay plan")?
                .validate_log_snapshot(view, actual)?;
        }
        Ok(())
    }
    fn build_replay_streams(&mut self, reader: &GcPageReader) -> Result<()> {
        let mut plans = BTreeMap::new();
        for (captured_index, captured) in self.contract.streams.iter().enumerate() {
            let inventory = self.inventory(captured.scope)?;
            reader.with_region_view(captured.scope.region, |view| {
                let empty = PhysicalStream::default();
                let physical = inventory.streams.get(&captured.stream).unwrap_or(&empty);
                self.validate_stream(view, captured, physical)?;
                let start = if namespace(captured.stream)? == Namespace::Eligible {
                    self.replay_start(captured.scope, captured.stream)?
                } else {
                    None
                };
                let plan = SelectedStreamReplay {
                    scope: captured.scope,
                    stream: captured.stream,
                    batch: self.id(),
                    evidence: ReplayEvidence::Known {
                        captured_index,
                        start,
                    },
                    log_entry_counts: log_entry_counts(view, physical)?,
                    kind: if captured.state.is_abandoned() {
                        StreamReplayKind::Discharged
                    } else if namespace(captured.stream)? == Namespace::Retained {
                        StreamReplayKind::Maintenance
                    } else {
                        StreamReplayKind::Known
                    },
                    baseline_commits: captured.state.application_commits(),
                };
                ensure!(
                    plans
                        .insert((captured.scope, captured.stream), plan)
                        .is_none(),
                    "duplicate known replay stream"
                );
                Ok(())
            })?;
        }
        for inventory in self.inventories.values() {
            reader.with_region_view(inventory.scope.region, |view| {
                for (&stream, physical) in &inventory.streams {
                    if plans.contains_key(&(inventory.scope, stream)) { continue; }
                    ensure!(closed_cuts::is_application_log_stream(stream) && stream >= self.birth_floor(),
                        "visible stream absent from capture contract and ineligible for untrimmed birth");
                    validate_untrimmed(physical)?;
                    let plan = SelectedStreamReplay { scope: inventory.scope, stream, batch: self.id(),
                        evidence: ReplayEvidence::BornUntrimmed, log_entry_counts: log_entry_counts(view, physical)?, kind:StreamReplayKind::BornUntrimmed, baseline_commits:0, };
                    plans.insert((inventory.scope, stream), plan);
                }
                Ok(())
            })?;
        }
        self.replay_streams = plans;
        Ok(())
    }
    pub(crate) fn id(&self) -> ControlBatchId {
        self.envelope.id
    }
    pub(crate) fn copies(&self) -> impl Iterator<Item = &CarriedCopyWitness> {
        self.copies.iter()
    }
    pub(crate) fn roots(&self) -> impl Iterator<Item = &CarriedRootFact> {
        self.roots.iter()
    }
    pub(crate) fn sizes(&self) -> impl Iterator<Item = &CarriedSizeFact> {
        self.sizes.iter()
    }
    pub(crate) fn streams(&self) -> impl Iterator<Item = &CapturedStream> {
        self.contract.streams.iter()
    }
    pub(crate) fn floors(&self) -> impl Iterator<Item = &ControlFloors> {
        self.floors.values()
    }
    pub(crate) fn contract(&self) -> &CaptureContract {
        &self.contract
    }
    fn stream(&self, scope: ControlScope, stream: u32) -> Option<&CapturedStream> {
        // CaptureContract validation requires strict (scope, stream) order.
        // The private bundle is exposed only after that validation completes.
        self.contract
            .streams
            .binary_search_by_key(&(scope, stream), |s| (s.scope, s.stream))
            .ok()
            .map(|index| &self.contract.streams[index])
    }
    pub(super) fn cut_for_start(
        &self,
        scope: ControlScope,
        stream: u32,
    ) -> Result<Option<&ControlCut>> {
        ensure!(
            namespace(stream)? == Namespace::Eligible,
            "maintenance observation is not replay cut authority"
        );
        let captured = self
            .stream(scope, stream)
            .context("stream absent from validated contract")?;
        Ok(match &captured.state {
            CapturedStreamState::Closed(c) => Some(c),
            CapturedStreamState::GenesisRetained { .. }
            | CapturedStreamState::Abandoned(_)
            | CapturedStreamState::SupersededPrefix(_) => None,
        })
    }
    pub(crate) fn replay_start(
        &self,
        scope: ControlScope,
        stream: u32,
    ) -> Result<Option<CertifiedStreamStart>> {
        self.cut_for_start(scope, stream)?
            .map(|_| CertifiedStreamStart::from_bundle(self, scope, stream))
            .transpose()
    }
    fn validate_stream(
        &self,
        view: &BlockRegionBackendView<'_>,
        captured: &CapturedStream,
        physical: &PhysicalStream,
    ) -> Result<()> {
        match &captured.state {
            CapturedStreamState::Abandoned(a) => super::inventory::validate_endpoint(
                view,
                captured.scope,
                captured.stream,
                physical,
                &a.endpoint,
                None,
            )?,
            CapturedStreamState::SupersededPrefix(p) => super::inventory::validate_endpoint(
                view,
                captured.scope,
                captured.stream,
                physical,
                &p.endpoint,
                Some(p.resume),
            )?,
            CapturedStreamState::GenesisRetained { first_log, .. } => {
                if let Some(anchor) = first_log {
                    let first = physical
                        .logs
                        .first()
                        .context("retained genesis anchor missing")?;
                    ensure!(
                        first.block == anchor.block
                            && first.generation == anchor.generation
                            && first.sequence == 0,
                        "retained genesis anchor changed"
                    );
                }
                ensure!(
                    physical.logs.first().is_none_or(|b| b.sequence == 0),
                    "genesis history does not start at zero"
                );
                ensure!(
                    physical
                        .logs
                        .windows(2)
                        .all(|p| p[0].sequence.checked_add(1) == Some(p[1].sequence)),
                    "genesis log sequence gap"
                );
                // None explicitly permits future seq0 allocations, regardless
                // of physical generation. Provisional tails are recovery work.
            }
            CapturedStreamState::Closed(_)
                if namespace(captured.stream)? == Namespace::Eligible =>
            {
                let start = self
                    .replay_start(captured.scope, captured.stream)?
                    .context("closed stream lacks replay start")?;
                CommittedStreamCursor::from_certified_start(
                    view,
                    captured.scope.region,
                    physical,
                    &start,
                )?;
            }
            CapturedStreamState::Closed(_) => {} // retained maintenance, never skipped
        }
        Ok(())
    }
    fn covers_origin(&self, certificate: &GcCopyCertificate) -> Result<bool> {
        self.covers_publication(certificate.origin)
    }
    fn covers_publication(
        &self,
        origin: crate::runtime::transaction::persist::GcPublicationOrigin,
    ) -> Result<bool> {
        if let Some(CapturedStream {
            state: CapturedStreamState::Abandoned(a),
            ..
        }) = self.stream(ref_scope(origin.initial), origin.stream)
        {
            let Some(boundary) = a.last_committed else {
                return Ok(false);
            };
            return origin_before(
                origin.final_log_block,
                origin.final_log_generation,
                origin.final_log_sequence,
                origin.final_log_entry,
                boundary.position,
            );
        }
        let Some(cut) = self.cut_for_start(ref_scope(origin.initial), origin.stream)? else {
            return Ok(false);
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
    fn validate_floor_bounds(&self, certificates: &[GcCopyCertificate]) -> Result<()> {
        for (&scope, floor) in &self.floors {
            let mut commits = 0u64;
            for stream in self.contract.streams.iter().filter(|s| s.scope == scope) {
                if closed_cuts::is_application_log_stream(stream.stream) {
                    ensure!(
                        floor.next_stream_id > stream.stream,
                        "capture stream allocation floor too low"
                    );
                    commits = commits
                        .checked_add(stream.state.application_commits())
                        .context("capture count overflow")?;
                } else {
                    ensure!(
                        stream.state.application_commits() == 0,
                        "maintenance stream contributes application commits"
                    );
                }
            }
            ensure!(
                floor.forgotten_application_commits.checked_add(commits)
                    == Some(floor.application_commits),
                "capture application count mismatch"
            );
            if scope == self.envelope.id.scope {
                ensure!(
                    floor.next_control_serial > self.id().serial
                        && floor.next_attempt_nonce > self.id().nonce,
                    "capture control allocation floor too low"
                );
            }
            for c in certificates
                .iter()
                .filter(|c| ref_scope(c.expected) == scope)
            {
                ensure!(
                    floor.next_object_id > c.origin.initial.object
                        && floor.next_copy_serial > c.serial
                        && floor.next_gc_epoch > c.epoch,
                    "capture copy allocation floor too low"
                );
            }
        }
        let object_floor = self
            .floors
            .values()
            .map(|f| f.next_object_id)
            .max()
            .unwrap_or(0);
        ensure!(
            self.roots
                .iter()
                .flat_map(|r| r.roots.iter())
                .all(|id| *id < object_floor),
            "capture root exceeds object allocation frontier"
        );
        Ok(())
    }
    /// Writer-side preflight only. Success is NOT capture completeness, class
    /// discharge or publication authority; the writer must derive and persist
    /// the proposed batch under quiescence before it can replace this bundle.
    pub(crate) fn validate_transition(
        &self,
        next: &CaptureContract,
        floors: &[ControlFloors],
    ) -> Result<()> {
        self.validate_transition_inner(next, floors, None)
    }

    /// Omission requires an actual previous-absence/owner/pin/lease witness.
    /// This preflight does not grant publication or physical retirement authority.
    pub(crate) fn validate_transition_forgetting(
        &self,
        reader: &GcPageReader,
        next: &CaptureContract,
        floors: &[ControlFloors],
        witness: &StreamForgettingWitness<'_, '_>,
    ) -> Result<()> {
        witness.validate(reader, self, next, floors)?;
        self.validate_transition_inner(next, floors, Some(witness))
    }

    fn validate_transition_inner(
        &self,
        next: &CaptureContract,
        floors: &[ControlFloors],
        witness: Option<&StreamForgettingWitness<'_, '_>>,
    ) -> Result<()> {
        ensure!(
            next.regions == self.contract.regions
                && !(self.contract.dependencies == CaptureDependencyPolicy::RetainImmutableLayouts
                    && next.dependencies == CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc),
            "capture changes mapped scopes or dependency policy"
        );
        // Reuse structural validation without constructing a semantic witness.
        ControlCarrier {
            id: self.id(),
            ordinal: 1,
            payload: ControlPayload::CaptureContract(next.clone()),
        }
        .encode()?;
        for old in &self.contract.streams {
            let new = match next
                .streams
                .iter()
                .find(|s| s.scope == old.scope && s.stream == old.stream)
            {
                Some(new) => new,
                None if witness.is_some_and(|w| w.omits(old.scope, old.stream)) => continue,
                None => bail!("capture dropped previous stream"),
            };
            let (old_object, old_undo) = data_floors(&old.state);
            let (new_object, new_undo) = data_floors(&new.state);
            ensure!(
                new_object >= old_object && new_undo >= old_undo,
                "capture data floor regressed"
            );
            if validate_endpoint_transition(old, new)? {
                continue;
            }
            match (&old.state, &new.state) {
                (CapturedStreamState::Closed(a), CapturedStreamState::Closed(b)) => {
                    ensure!(
                        (b.closed.sequence, b.closed.entry) >= (a.closed.sequence, a.closed.entry)
                            && b.application_commits >= a.application_commits,
                        "capture cut/count regressed"
                    );
                    let progressed =
                        (b.closed.sequence, b.closed.entry) > (a.closed.sequence, a.closed.entry);
                    if progressed && closed_cuts::is_application_log_stream(old.stream) {
                        ensure!(
                            b.application_commits > a.application_commits,
                            "advancing application cut did not increase commit count"
                        );
                    }
                    if !closed_cuts::is_application_log_stream(old.stream) {
                        ensure!(
                            a.application_commits == 0 && b.application_commits == 0,
                            "maintenance transition contributes application commits"
                        );
                    }
                    if let ControlResume::FullyRetiredEmpty { next_log_sequence } = a.resume {
                        let next_start = match b.resume {
                            ControlResume::RetainedBoundary(p) => p.sequence,
                            ControlResume::RetiredThroughBlock { first_retained } => {
                                first_retained.sequence
                            }
                            ControlResume::FullyRetiredEmpty { next_log_sequence } => {
                                next_log_sequence
                            }
                        };
                        ensure!(
                            next_start >= next_log_sequence,
                            "capture empty log floor regressed"
                        );
                        // Once empty authority retires the closing append path,
                        // a later LP cannot appear in that old closing block.
                        ensure!(
                            !progressed || b.closed.sequence >= next_log_sequence,
                            "capture advanced inside a retired empty prefix"
                        );
                    }
                    if (a.closed.sequence, a.closed.entry) == (b.closed.sequence, b.closed.entry) {
                        ensure!(
                            a.closed == b.closed
                                && a.final_txid == b.final_txid
                                && a.application_commits == b.application_commits,
                            "unchanged cut identity/count changed"
                        );
                    }
                }
                (CapturedStreamState::Closed(_), _) => bail!("closed capture became genesis"),
                (
                    CapturedStreamState::GenesisRetained {
                        first_log: a,
                        next_log_sequence: af,
                        ..
                    },
                    CapturedStreamState::GenesisRetained {
                        first_log: b,
                        next_log_sequence: bf,
                        ..
                    },
                ) => {
                    ensure!(
                        bf >= af && a.is_none_or(|p| Some(p) == *b),
                        "capture genesis anchor/floor regressed"
                    );
                }
                _ => {} // Genesis -> Closed still requires writer's real LP scan.
            }
        }
        let mut seen = BTreeSet::new();
        for new in floors {
            ensure!(seen.insert(new.scope), "duplicate transition floors");
            let old = self
                .floors
                .get(&new.scope)
                .context("transition floor has unknown scope")?;
            ensure!(
                new.forgotten_application_commits >= old.forgotten_application_commits
                    && (witness.is_some()
                        || new.forgotten_application_commits == old.forgotten_application_commits),
                "anonymous count transfer lacks forgetting witness"
            );
            ensure!(
                new.next_object_id >= old.next_object_id
                    && new.next_stream_id >= old.next_stream_id
                    && new.next_copy_serial >= old.next_copy_serial
                    && new.next_control_serial >= old.next_control_serial
                    && new.next_attempt_nonce >= old.next_attempt_nonce
                    && new.next_gc_epoch >= old.next_gc_epoch
                    && new.application_commits >= old.application_commits,
                "capture scalar floor regressed"
            );
        }
        ensure!(
            seen.len() == self.floors.len(),
            "transition omits scoped floors"
        );
        for stream in &next.streams {
            namespace(stream.stream)?;
        }
        Ok(())
    }
}
fn validate_untrimmed(physical: &PhysicalStream) -> Result<()> {
    ensure!(
        physical.logs.first().is_none_or(|log| log.sequence == 0),
        "untrimmed birth history does not start at sequence zero"
    );
    ensure!(
        physical
            .logs
            .windows(2)
            .all(|pair| pair[0].sequence.checked_add(1) == Some(pair[1].sequence)),
        "untrimmed birth history has a log sequence gap"
    );
    Ok(())
}
fn log_entry_counts(
    view: &BlockRegionBackendView<'_>,
    physical: &PhysicalStream,
) -> Result<Vec<u32>> {
    physical
        .logs
        .iter()
        .map(|log| Ok(view.log_block_header(log.block)?.entry_count))
        .collect()
}
fn same_physical_stream(a: &PhysicalStream, b: &PhysicalStream) -> bool {
    a.logs.len() == b.logs.len()
        && a.logs.iter().zip(&b.logs).all(|(a, b)| {
            a.block == b.block && a.generation == b.generation && a.sequence == b.sequence
        })
        && a.object_chunks == b.object_chunks
        && a.undo_chunks == b.undo_chunks
        && a.next_log_sequence == b.next_log_sequence
        && a.next_object_sequence == b.next_object_sequence
        && a.next_undo_sequence == b.next_undo_sequence
}
#[derive(Clone, Copy, Eq, PartialEq)]
enum Namespace {
    Eligible,
    Retained,
}
pub(crate) fn is_prefix_eligible_stream(stream: u32) -> Result<bool> {
    Ok(namespace(stream)? == Namespace::Eligible)
}

fn namespace(stream: u32) -> Result<Namespace> {
    if closed_cuts::is_application_log_stream(stream) || stream == GC_RELOCATION_STREAM {
        return Ok(Namespace::Eligible);
    }
    if matches!(
        stream,
        PAGED_GC_STREAM | GC_COPY_STREAM | GC_CONTROL_STREAM | GC_CARRIER_STREAM
    ) {
        return Ok(Namespace::Retained);
    }
    bail!("unsupported capture stream namespace")
}
fn ref_scope(r: crate::runtime::transaction::persist::GcObjectRecordRef) -> ControlScope {
    ControlScope {
        incarnation_high: r.incarnation_high,
        incarnation_low: r.incarnation_low,
        region: r.region,
    }
}
fn data_floors(state: &CapturedStreamState) -> (u32, u32) {
    state.data_floors()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) mod birth_tests;
