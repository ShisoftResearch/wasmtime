//! Global root/size publication metadata reduction. Scanning reads LP metadata
//! only; body validation happens after all regions and all versions are joined.
//! Inventories and certified cuts are supplied by the shared recovery session;
//! this module never discovers storage or grants prefix authority.
use super::closed_cuts::ClosedLogPosition;
use super::committed_scan::{
    CommittedPublicationIdentity, CommittedScanEvent, CommittedStreamCursor, RecoveryLogIndex,
    ReplayPosition, ScanStatus,
};
use super::control::inventory::PhysicalInventory;
use super::control::semantic::ValidatedControlBundle;
use super::*;
use crate::runtime::transaction::persist::{
    GcPageReader,
    gc_control::{ControlBatchId, ControlScope},
};
use crate::runtime::transaction::{
    PersistentRootKey, persistent_root_key_from_logical_id, persistent_root_logical_id,
};
use crate::runtime::vm::block_region::MappedGcReadBackend;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Key {
    Root(PersistentRootKey),
    Size(Option<u32>, u32),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct OrdinaryPublication {
    region: u32,
    position: ReplayPosition,
    publication: CommittedPublicationIdentity,
    entry: TxLogEntry,
}
#[derive(Clone, Debug, Eq, PartialEq)]
enum Evidence {
    Ordinary(OrdinaryPublication),
    #[cfg(feature = "transaction-gc-offset-moving")]
    PhysicalRoot {
        batch: ControlBatchId,
        root: crate::runtime::transaction::persist::direct_move::DirectMoveRoot,
    },
    CarriedRoot {
        batch: ControlBatchId,
        roots: Vec<u64>,
    },
    CarriedSize {
        batch: ControlBatchId,
        pages: u64,
    },
}
/// All versions remain until global canonical conflict validation completes.
/// No public insertion API accepts fabricated publication/commit descriptors.
#[derive(Debug, Default)]
pub(crate) struct NonobjectMetadata {
    groups: BTreeMap<(Key, u32), Evidence>,
    suffix_observations: BTreeMap<u32, Option<RegionalSuffixObservation>>,
    poisoned: bool,
}

#[derive(Debug, Eq, PartialEq)]
struct RegionalSuffixObservation {
    scope: ControlScope,
    baseline: Option<(ControlBatchId, [u8; 32])>,
    streams: BTreeMap<u32, Option<ClosedLogPosition>>,
    conflicted: bool,
}

impl RegionalSuffixObservation {
    fn new(scope: ControlScope, bundle: Option<&ValidatedControlBundle>) -> Self {
        Self {
            scope,
            baseline: bundle.map(|bundle| (bundle.id(), bundle.envelope().digest)),
            streams: BTreeMap::new(),
            conflicted: false,
        }
    }

    fn record_stream(&mut self, stream: u32, last: Option<ClosedLogPosition>) {
        if self
            .streams
            .insert(stream, last)
            .is_some_and(|old| old != last)
        {
            self.conflicted = true;
        }
    }
}
#[derive(Debug)]
pub(crate) struct SelectedNonobjectMetadata {
    selected: Vec<(Key, u32, Evidence)>,
}
/// Decoded values only, never commit or retirement proof. Locations are absent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecoveredNonobjectRoot {
    pub(crate) logical_id: u64,
    pub(crate) key: PersistentRootKey,
    pub(crate) version: u32,
    pub(crate) roots: Vec<u64>,
}
#[derive(Debug, Default)]
pub(crate) struct NonobjectFacts {
    pub(crate) roots: Vec<RecoveredNonobjectRoot>,
    pub(crate) sizes: Vec<RecoveredTMemorySizeWinner>,
}
impl NonobjectMetadata {
    pub(crate) fn new() -> Self {
        Self::default()
    }
    /// Recovery-only scan: provisional/abandoned transactions are not
    /// publications. Their undo handling remains in the parent replay path.
    pub(crate) fn scan_region(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
        inventory: &PhysicalInventory,
        bundle: Option<&ValidatedControlBundle>,
    ) -> Result<()> {
        ensure!(!self.poisoned, "nonobject metadata requires restart");
        let result = self.scan_inner(view, region, inventory, bundle);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn scan_inner(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
        inventory: &PhysicalInventory,
        bundle: Option<&ValidatedControlBundle>,
    ) -> Result<()> {
        let incarnation = view.storage_incarnation()?;
        ensure!(
            inventory.scope.region == region
                && inventory.scope.incarnation_high == incarnation.high
                && inventory.scope.incarnation_low == incarnation.low,
            "nonobject inventory storage scope mismatch"
        );
        let mut suffixes = RegionalSuffixObservation::new(inventory.scope, bundle);
        if let Some(bundle) = bundle {
            // Use the selected bundle's complete replay plan, including born
            // streams and captured streams with no remaining physical prefix.
            // A second caller-provided index cannot change that authority.
            let selected = bundle.inventory(inventory.scope)?;
            bundle.validate_inventory(view, inventory)?;
            let empty = super::control::inventory::PhysicalStream::default();
            for plan in bundle.replay_streams().filter(|plan| {
                plan.scope() == inventory.scope
                    && closed_cuts::is_application_log_stream(plan.stream())
            }) {
                let index = selected.streams.get(&plan.stream()).unwrap_or(&empty);
                plan.validate_selected(bundle, view)?;
                if plan.is_discharged() {
                    suffixes.record_stream(plan.stream(), None);
                    continue;
                }
                let mut cursor = plan.cursor(bundle, view)?;
                let last = self.scan_cursor(view, region, index, &mut cursor)?;
                suffixes.record_stream(plan.stream(), last);
            }
        } else {
            for (&stream, index) in &inventory.streams {
                if !closed_cuts::is_application_log_stream(stream) {
                    continue;
                }
                let mut cursor = CommittedStreamCursor::new(incarnation, stream);
                let last = self.scan_cursor(view, region, index, &mut cursor)?;
                suffixes.record_stream(stream, last);
            }
        }
        self.record_suffix_observation(suffixes);
        Ok(())
    }
    fn scan_cursor(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
        index: &dyn RecoveryLogIndex,
        cursor: &mut CommittedStreamCursor,
    ) -> Result<Option<ClosedLogPosition>> {
        let mut last = None;
        loop {
            let progress = cursor.step(view, index, 256, &mut |event| {
                match event {
                    CommittedScanEvent::Entry {
                        entry,
                        position,
                        publication,
                    } => {
                        if entry.role()? != TxLogEntryRole::TObjectPub {
                            return Ok(());
                        }
                        let Some(key) = normalize(entry.logical_id)? else {
                            return Ok(());
                        };
                        self.insert(
                            key,
                            entry.version,
                            Evidence::Ordinary(OrdinaryPublication {
                                region,
                                position,
                                publication,
                                entry,
                            }),
                        )?;
                    }
                    CommittedScanEvent::Commit { txid, after } => {
                        last = Some(ClosedLogPosition {
                            incarnation_high: after.incarnation.high,
                            incarnation_low: after.incarnation.low,
                            region,
                            stream: after.stream,
                            log_block: after.block,
                            log_generation: after.generation,
                            block_sequence: after.sequence,
                            next_entry: after.entry,
                            final_txid: txid,
                        });
                    }
                    CommittedScanEvent::Begin { .. } => {}
                }
                Ok(())
            })?;
            match progress.status {
                ScanStatus::More => {}
                ScanStatus::Exhausted | ScanStatus::AwaitingCommit => break,
            }
        }
        Ok(last)
    }
    /// Explicit untrimmed input, also valid for volatile test views. No durable
    /// prefix is inferred and no alternate incarnation is fabricated: the view
    /// supplies its ordinary replay identity, and the cursor requires seq0.
    pub(crate) fn scan_untrimmed_streams(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
        streams: &[RecoveredStream],
    ) -> Result<()> {
        ensure!(!self.poisoned, "nonobject metadata requires restart");
        let result = (|| {
            let incarnation = view.replay_incarnation()?;
            let mut suffixes = RegionalSuffixObservation::new(
                ControlScope {
                    incarnation_high: incarnation.high,
                    incarnation_low: incarnation.low,
                    region,
                },
                None,
            );
            for stream in streams {
                if !closed_cuts::is_application_log_stream(stream.stream_id) {
                    continue;
                }
                let mut cursor = CommittedStreamCursor::new(incarnation, stream.stream_id);
                let last = self.scan_cursor(view, region, stream, &mut cursor)?;
                suffixes.record_stream(stream.stream_id, last);
            }
            self.record_suffix_observation(suffixes);
            Ok(())
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    /// Merge regional parts before any local winner selection. All versions and
    /// their original region-local provenance survive; block IDs are not rebased.
    pub(crate) fn append(&mut self, other: Self) -> Result<()> {
        ensure!(!self.poisoned, "nonobject metadata requires restart");
        let result = (|| {
            ensure!(
                !other.poisoned,
                "incoming nonobject metadata requires restart"
            );
            for ((key, version), evidence) in other.groups {
                self.insert(key, version, evidence)?;
            }
            for (region, observation) in other.suffix_observations {
                self.merge_suffix_observation(region, observation);
            }
            Ok(())
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn record_suffix_observation(&mut self, observation: RegionalSuffixObservation) {
        self.merge_suffix_observation(
            observation.scope.region,
            (!observation.conflicted).then_some(observation),
        );
    }

    fn merge_suffix_observation(
        &mut self,
        region: u32,
        observation: Option<RegionalSuffixObservation>,
    ) {
        match self.suffix_observations.entry(region) {
            alloc::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(observation);
            }
            alloc::collections::btree_map::Entry::Occupied(mut entry) => {
                if entry.get() != &observation {
                    entry.insert(None);
                }
            }
        }
    }

    /// Optional observation for fresh F capture in the same write-free recovery
    /// callback. Saved-cut validation must independently replay its boundary.
    pub(super) fn observed_suffix(
        &self,
        scope: ControlScope,
        bundle: Option<&ValidatedControlBundle>,
        stream: u32,
    ) -> Option<Option<ClosedLogPosition>> {
        if self.poisoned {
            return None;
        }
        let observation = self.suffix_observations.get(&scope.region)?.as_ref()?;
        let baseline = bundle.map(|bundle| (bundle.id(), bundle.envelope().digest));
        if observation.scope != scope || observation.baseline != baseline {
            return None;
        }
        observation.streams.get(&stream).copied()
    }
    /// Facts can enter only through the selected semantic bundle; there is no
    /// constructor accepting arbitrary decoded carried roots or sizes.
    pub(crate) fn include_carried(&mut self, bundle: &ValidatedControlBundle) -> Result<()> {
        ensure!(!self.poisoned, "nonobject metadata requires restart");
        let result = (|| {
            #[cfg(feature = "transaction-gc-offset-moving")]
            for root in bundle.physical_roots() {
                self.insert(
                    Key::Root(root.key),
                    root.version,
                    Evidence::PhysicalRoot {
                        batch: bundle.id(),
                        root: root.clone(),
                    },
                )?;
            }
            for root in bundle.roots() {
                #[cfg(feature = "transaction-gc-offset-moving")]
                if bundle
                    .physical_roots()
                    .iter()
                    .any(|r| r.key == root.key() && r.version == root.version())
                {
                    continue;
                }
                self.insert(
                    Key::Root(root.key()),
                    root.version(),
                    Evidence::CarriedRoot {
                        batch: bundle.id(),
                        roots: root.roots().to_vec(),
                    },
                )?;
            }
            for size in bundle.sizes() {
                self.insert(
                    Key::Size(size.instance(), size.memory()),
                    size.version(),
                    Evidence::CarriedSize {
                        batch: bundle.id(),
                        pages: size.pages(),
                    },
                )?;
            }
            Ok(())
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn insert(&mut self, key: Key, version: u32, evidence: Evidence) -> Result<()> {
        #[cfg(test)]
        crate::runtime::transaction::recovery_measurement::native(|n, valid| {
            crate::runtime::transaction::recovery_measurement::increment(
                &mut n.nonobject_reduction_visits,
                valid,
            )
        });
        if let Some(previous) = self.groups.get(&(key, version)) {
            // Ordinary equality includes final LP, ordinal, incarnation, region,
            // entry position and full entry including generation. Same bytes or
            // same data pointer do not identify a committed publication.
            // Carried/ordinary are distinct evidence variants: equal version
            // always conflicts, even if materialized values would be identical.
            ensure!(
                *previous == evidence,
                "conflicting canonical nonobject publication for {key:?} version {version}"
            );
        } else {
            self.groups.insert((key, version), evidence);
        }
        #[cfg(test)]
        crate::runtime::transaction::recovery_measurement::native(|n, valid| {
            crate::runtime::transaction::recovery_measurement::increment(
                &mut n.nonobject_reduction_successes,
                valid,
            )
        });
        Ok(())
    }
    /// Nonconsuming local selection for standalone recovery. Keep all groups
    /// available for a later global merge; clone only each final selected value.
    pub(crate) fn selected(&self) -> Result<SelectedNonobjectMetadata> {
        ensure!(!self.poisoned, "nonobject metadata requires restart");
        let mut selected = Vec::new();
        let mut pending: Option<(Key, u32, &Evidence)> = None;
        for (&(key, version), evidence) in &self.groups {
            if let Some((old_key, old_version, old)) = pending {
                if old_key != key {
                    selected.push((old_key, old_version, old.clone()));
                }
            }
            pending = Some((key, version, evidence));
        }
        if let Some((key, version, evidence)) = pending {
            selected.push((key, version, evidence.clone()));
        }
        Ok(SelectedNonobjectMetadata { selected })
    }
    /// Consumes all-version canonical groups into one highest version per key.
    /// Only after this global operation may a selected body be read.
    pub(crate) fn finish(self) -> Result<SelectedNonobjectMetadata> {
        ensure!(!self.poisoned, "nonobject metadata requires restart");
        let mut selected: Vec<(Key, u32, Evidence)> = Vec::new();
        for ((key, version), evidence) in self.groups {
            if let Some(last) = selected.last_mut() {
                if last.0 == key {
                    *last = (key, version, evidence);
                    continue;
                }
            }
            selected.push((key, version, evidence));
        }
        Ok(SelectedNonobjectMetadata { selected })
    }
}
impl SelectedNonobjectMetadata {
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(crate) fn physical_roots(
        &self,
        reader: &GcPageReader,
    ) -> Result<Vec<crate::runtime::transaction::persist::direct_move::DirectMoveRoot>> {
        use crate::runtime::transaction::persist::direct_move::DirectMoveRoot;
        let mut roots = Vec::new();
        for (key, version, evidence) in &self.selected {
            let Key::Root(key) = key else {
                continue;
            };
            match evidence {
                Evidence::PhysicalRoot { root, .. } => roots.push(root.clone()),
                Evidence::Ordinary(origin) => reader.with_region_view(origin.region, |view| {
                    let mut facts = NonobjectFacts::default();
                    decode_selected(view, origin, Key::Root(*key), *version, &mut facts)?;
                    let entry = origin.entry;
                    with_publication_payload(
                        view,
                        &DataChunkIndex,
                        entry.data_block,
                        entry.data_offset,
                        &mut |_, _, payload| {
                            ensure!(payload.len() % 16 == 0, "invalid physical root framing");
                            let root = DirectMoveRoot {
                                key: *key,
                                version: *version,
                                slots: payload
                                    .chunks_exact(16)
                                    .map(|s| s.try_into().unwrap())
                                    .collect(),
                            };
                            root.validate()?;
                            roots.push(root);
                            Ok(())
                        },
                    )
                })?,
                _ => bail!("moving control requires exact physical root evidence"),
            }
        }
        roots.sort_by_key(|r| r.key);
        Ok(roots)
    }

    pub(crate) fn materialize(self, reader: &GcPageReader) -> Result<NonobjectFacts> {
        self.materialize_with(|origin, key, version, facts| {
            reader.with_region_view(origin.region, |view| {
                decode_selected(view, origin, key, version, facts)
            })
        })
    }
    /// Global region routing supplied by the parent merge. Empty selected sets
    /// need no backend; each ordinary selected source requires its exact scope.
    pub(crate) fn materialize_backends(
        self,
        backends: &BTreeMap<u32, MappedGcReadBackend>,
    ) -> Result<NonobjectFacts> {
        self.materialize_with(|origin, key, version, facts| {
            let backend = backends
                .get(&origin.region)
                .context("selected nonobject region has no mapped backend")?;
            decode_selected(
                &BlockRegionBackendView::new(backend),
                origin,
                key,
                version,
                facts,
            )
        })
    }
    /// Direct single-view path. Reject every foreign selected ordinary source
    /// before reading any body; carried facts have no physical data location.
    pub(crate) fn materialize_region(
        self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
    ) -> Result<NonobjectFacts> {
        ensure!(
            self.selected.iter().all(|(_, _, e)| match e {
                Evidence::Ordinary(origin) => origin.region == region,
                _ => true,
            }),
            "single-view nonobject materialization has a foreign selected region"
        );
        self.materialize_with(|origin, key, version, facts| {
            decode_selected(view, origin, key, version, facts)
        })
    }
    fn materialize_with(
        self,
        mut route: impl FnMut(&OrdinaryPublication, Key, u32, &mut NonobjectFacts) -> Result<()>,
    ) -> Result<NonobjectFacts> {
        let mut facts = NonobjectFacts::default();
        for (key, version, evidence) in self.selected {
            #[cfg(test)]
            crate::runtime::transaction::recovery_measurement::native(|n, valid| {
                crate::runtime::transaction::recovery_measurement::increment(
                    &mut n.nonobject_materialization_attempts,
                    valid,
                )
            });
            match evidence {
                #[cfg(feature = "transaction-gc-offset-moving")]
                Evidence::PhysicalRoot { root, .. } => {
                    facts.roots.push(RecoveredNonobjectRoot {
                        logical_id: persistent_root_logical_id(root.key)?,
                        key: root.key,
                        version: root.version,
                        roots: root.object_ids()?,
                    });
                }
                Evidence::CarriedRoot { roots, .. } => {
                    let Key::Root(key) = key else {
                        bail!("carried root key mismatch");
                    };
                    facts.roots.push(RecoveredNonobjectRoot {
                        logical_id: persistent_root_logical_id(key)?,
                        key,
                        version,
                        roots,
                    });
                }
                Evidence::CarriedSize { pages, .. } => {
                    let Key::Size(owner_instance, memory_index) = key else {
                        bail!("carried size key mismatch");
                    };
                    facts.sizes.push(RecoveredTMemorySizeWinner {
                        owner_instance,
                        memory_index,
                        version,
                        new_pages: pages,
                    });
                }
                Evidence::Ordinary(origin) => route(&origin, key, version, &mut facts)?,
            }
            #[cfg(test)]
            crate::runtime::transaction::recovery_measurement::native(|n, valid| {
                crate::runtime::transaction::recovery_measurement::increment(
                    &mut n.nonobject_materialization_successes,
                    valid,
                )
            });
        }
        Ok(facts)
    }
}
fn decode_selected(
    view: &BlockRegionBackendView<'_>,
    origin: &OrdinaryPublication,
    key: Key,
    version: u32,
    facts: &mut NonobjectFacts,
) -> Result<()> {
    ensure!(
        view.replay_incarnation()? == origin.publication.final_lp.incarnation,
        "selected nonobject storage incarnation changed"
    );
    let entry = origin.entry;
    ensure!(
        validate_entry_data_block(view, entry)?,
        "selected nonobject body missing or reused"
    );
    validate_committed_entry(view, &DataChunkIndex, entry)?;
    with_publication_payload(
        view,
        &DataChunkIndex,
        entry.data_block,
        entry.data_offset,
        &mut |_, _, payload| validate_gc_record_blocks(view, entry, payload.len()),
    )?;
    let winner = RecoveryWinner {
        logical_id: entry.logical_id,
        version,
        data_block: entry.data_block,
        data_offset: entry.data_offset,
    };
    match key {
        Key::Root(key) => {
            let roots = classify_root_object_ids(
                view,
                &DataChunkIndex,
                &winner,
                packed_granule_domain(entry.logical_id)?,
            )?;
            ensure!(
                roots.iter().all(|id| *id < 1u64 << 60),
                "root object ID exceeds persistent namespace"
            );
            facts.roots.push(RecoveredNonobjectRoot {
                logical_id: persistent_root_logical_id(key)?,
                key,
                version,
                roots,
            });
        }
        Key::Size(owner_instance, memory_index) => {
            let value = classify_tmemory_size_winner(view, &DataChunkIndex, &winner)?;
            ensure!(
                value.owner_instance == owner_instance && value.memory_index == memory_index,
                "selected size normalized key mismatch"
            );
            facts.sizes.push(value);
        }
    }
    Ok(())
}
fn normalize(logical: u64) -> Result<Option<Key>> {
    if let Some(key) = persistent_root_key_from_logical_id(logical)? {
        return Ok(Some(Key::Root(key)));
    }
    if matches!(
        packed_granule_domain(logical),
        Ok(PackedGranuleDomain::TMemorySize)
    ) {
        let (owner, memory) = unpack_tmemory_size_logical_id(logical)?;
        return Ok(Some(Key::Size(owner, memory)));
    }
    Ok(None)
}
#[cfg(test)]
mod tests;

mod validation;
pub(crate) use validation::{
    FramedRecordCursor, FramedRecordHeader, NonobjectValidationCursor, ValidatedNonobjectFacts,
};
