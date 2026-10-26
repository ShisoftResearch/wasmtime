//! Selected control metadata authority. No writer, retirement, or recovery
//! activation lives here. Constructors read the committed seal themselves.
//! Layout and PGC authority stay pinned; full completed-epoch replacement and
//! control/PGC rollover are still required. Scans are synchronous O(metadata)
//! with resident collections, not bounded-memory or constant-work operations.
use super::super::committed_scan::{CommittedScanEvent, CommittedStreamCursor, ScanStatus};
use super::carriers::CarrierScanCursor;
use super::inventory::{PhysicalInventory, PhysicalStream};
use super::*;
use crate::runtime::transaction::PersistentRootKey;
use crate::runtime::transaction::persist::gc_control::*;
use crate::runtime::transaction::persist::{GcCopyCertificate, GcCopyOriginIndex, GcPageReader};
use crate::runtime::transaction::{GC_COPY_STREAM, GC_RELOCATION_STREAM, PAGED_GC_STREAM};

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
#[derive(Debug)]
pub(crate) struct ValidatedControlBundle {
    envelope: ControlEnvelope,
    contract: CaptureContract,
    floors: BTreeMap<ControlScope, ControlFloors>,
    copies: Vec<CarriedCopyWitness>,
    roots: Vec<CarriedRootFact>,
    sizes: Vec<CarriedSizeFact>,
}
impl ValidatedControlBundle {
    /// The caller keeps all mapped views stable for this entire operation.
    /// No decoded envelope or caller boolean can construct this type.
    pub(crate) fn read_selected(
        reader: &GcPageReader,
        publisher_region: u32,
    ) -> Result<Option<Self>> {
        let selected = reader.with_region_view(publisher_region, |view| {
            let mut scan = ControlSealCursor::default();
            while !scan.step(view, publisher_region, 256)? {}
            let Some(seal) = scan.latest()? else {
                return Ok(None);
            };
            let envelope = seal.read_envelope(view, publisher_region)?;
            let mut carriers = CarrierScanCursor::new(envelope.clone())?;
            while !carriers.step(view, publisher_region, 256)? {}
            Ok(Some((envelope, carriers.finish()?)))
        })?;
        let Some((envelope, records)) = selected else {
            return Ok(None);
        };
        let mut contract = None;
        let mut floors = BTreeMap::new();
        let mut certificates = Vec::new();
        let mut roots = Vec::new();
        let mut sizes = Vec::new();
        for record in records {
            let root_key = record.payload.root_key()?;
            match record.payload {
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
        let mut inventories = Vec::new();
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
            for stream in inventory.streams.keys() {
                ensure!(
                    contract
                        .streams
                        .iter()
                        .any(|s| s.scope == inventory.scope && s.stream == *stream),
                    "visible stream absent from capture contract"
                );
            }
            inventories.push(inventory);
        }
        // Check namespace policy even for currently absent captured streams.
        for stream in &contract.streams {
            namespace(stream.stream)?;
        }
        let mut bundle = Self {
            envelope,
            contract,
            floors,
            copies: Vec::new(),
            roots,
            sizes,
        };
        bundle.validate_floor_bounds(&certificates)?;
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
                bundle.stream(scope, certificate.origin.stream).is_some(),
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
        for inventory in &inventories {
            reader.with_region_view(inventory.scope.region, |view| {
                for captured in bundle
                    .contract
                    .streams
                    .iter()
                    .filter(|s| s.scope == inventory.scope)
                {
                    let empty = PhysicalStream::default();
                    let physical = inventory.streams.get(&captured.stream).unwrap_or(&empty);
                    bundle.validate_stream(view, captured, physical)?;
                    if !closed_cuts::is_application_log_stream(captured.stream) {
                        continue;
                    }
                    let mut cursor = match bundle.replay_start(captured.scope, captured.stream)? {
                        Some(start) => CommittedStreamCursor::from_certified_start(
                            view,
                            captured.scope.region,
                            physical,
                            &start,
                        )?,
                        None => {
                            CommittedStreamCursor::new(view.storage_incarnation()?, captured.stream)
                        }
                    };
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
                                            region: captured.scope.region,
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
        Ok(Some(bundle))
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
        self.contract
            .streams
            .iter()
            .find(|s| s.scope == scope && s.stream == stream)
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
            CapturedStreamState::GenesisRetained { .. } => None,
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
        let origin = certificate.origin;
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
                    if let CapturedStreamState::Closed(c) = &stream.state {
                        commits = commits
                            .checked_add(c.application_commits)
                            .context("capture count overflow")?;
                    }
                } else if let CapturedStreamState::Closed(c) = &stream.state {
                    ensure!(
                        c.application_commits == 0,
                        "maintenance stream contributes application commits"
                    );
                }
            }
            ensure!(
                floor.application_commits == commits,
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
        ensure!(
            next.regions == self.contract.regions
                && next.dependencies == self.contract.dependencies,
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
            let new = next
                .streams
                .iter()
                .find(|s| s.scope == old.scope && s.stream == old.stream)
                .context("capture dropped previous stream")?;
            let (old_object, old_undo) = data_floors(&old.state);
            let (new_object, new_undo) = data_floors(&new.state);
            ensure!(
                new_object >= old_object && new_undo >= old_undo,
                "capture data floor regressed"
            );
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
#[derive(Clone, Copy, Eq, PartialEq)]
enum Namespace {
    Eligible,
    Retained,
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
    match state {
        CapturedStreamState::Closed(c) => (c.next_object_data_sequence, c.next_undo_data_sequence),
        CapturedStreamState::GenesisRetained {
            next_object_data_sequence,
            next_undo_data_sequence,
            ..
        } => (*next_object_data_sequence, *next_undo_data_sequence),
    }
}
#[cfg(test)]
mod tests;
