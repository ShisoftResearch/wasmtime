//! Prepared RAM installation for an admitted moving-offset epoch.
//!
//! This is not durable authority. The opaque producer proof supplies that
//! authority; the owner must retain sole-Store, GC, MVCC and native preparation
//! exclusion from preparation through all root writes. Abandoning this plan
//! changes no current mapping and leaves source records readable.

use super::object_heap::PreparedDirectMoveHeap;
use super::object_table::PreparedDirectMoveObjects;
use super::persist::GcObjectRecordRef;
use super::persist::direct_move::PreparedMovingEpoch;
use super::region_runtime::PreparedDirectMoveDirectory;
use super::{
    ObjectKind, ObjectTable, PersistentObjectRecordLocation, PersistentObjectRecordSource,
    TransactionRegionRuntime,
};
use crate::prelude::*;
use crate::runtime::vm::TxDataRecordHeader;
use crate::runtime::vm::block_region::{BLOCK_SIZE, MappedRegionSource};
use alloc::sync::Arc;

/// Completion bookkeeping for an installed move whose old sources can still
/// be pinned. The selected seal, rewritten roots and retirement cursor already
/// exist; resuming reclamation must not copy or normalize the graph again.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DirectMoveCompletion {
    pub(crate) next_epoch_floor: u64,
    pub(crate) trace_epoch: u64,
    pub(crate) tracing: bool,
}

/// Minted after selected normalization and RAM/E installation. The Store keeps
/// it behind the complete root rewrite before passing it to retirement. This
/// permits selective maintenance of an unfinished E, never generic collection
/// through the retained-graph gate.
#[derive(Debug)]
pub(crate) struct InstalledDirectMoveTopology {
    runtime: TransactionRegionRuntime,
    envelope: super::persist::gc_control::ControlEnvelope,
    protected: Vec<super::region_runtime::SourceKey>,
}

impl InstalledDirectMoveTopology {
    pub(crate) fn completion(
        &self,
        next_epoch_floor: u64,
        trace_epoch: u64,
        tracing: bool,
    ) -> DirectMoveCompletion {
        DirectMoveCompletion {
            next_epoch_floor,
            trace_epoch,
            tracing,
        }
    }

    pub(super) fn new(
        runtime: &TransactionRegionRuntime,
        selected: &crate::runtime::vm::block_region::ValidatedControlBundle,
    ) -> Result<Self> {
        ensure!(
            selected.moving_epoch().is_some_and(|e| e.normalized),
            "moving retirement requires selected normalization"
        );
        let mut protected = Vec::new();
        for member in selected.chain_members() {
            let r = member.reference;
            let last = u64::from(r.block)
                + (u64::from(r.offset) + u64::from(r.len) + 7) / BLOCK_SIZE as u64;
            protected.push(super::region_runtime::SourceKey {
                incarnation_high: r.incarnation_high,
                incarnation_low: r.incarnation_low,
                region: r.region,
                chunk: r.chunk,
                span_blocks: u32::try_from(last - u64::from(r.chunk) + 1)?,
                generation: r.generation,
            });
        }
        Ok(Self {
            runtime: runtime.clone(),
            envelope: selected.envelope().clone(),
            protected,
        })
    }

    pub(crate) fn runtime(&self) -> &TransactionRegionRuntime {
        &self.runtime
    }

    pub(crate) fn validate_selected(
        &self,
        selected: &crate::runtime::vm::block_region::ValidatedControlBundle,
    ) -> Result<()> {
        ensure!(
            selected.envelope() == &self.envelope,
            "moving retirement selected topology changed"
        );
        Ok(())
    }

    pub(crate) fn validate_retirement(&self, key: super::region_runtime::SourceKey) -> Result<()> {
        for protected in &self.protected {
            ensure!(
                !key.overlaps(*protected)?,
                "moving retirement overlaps selected current/E member"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(super) struct DirectMoveMapping {
    pub(super) expected: GcObjectRecordRef,
    pub(super) replacement: GcObjectRecordRef,
    pub(super) kind: ObjectKind,
    pub(super) expected_source: PersistentObjectRecordSource,
    pub(super) replacement_source: PersistentObjectRecordSource,
}

pub(super) fn same_source(
    a: &PersistentObjectRecordSource,
    b: &PersistentObjectRecordSource,
) -> bool {
    a.location == b.location && Arc::ptr_eq(&a.mapped_source, &b.mapped_source)
}

/// Native reader views may return fresh metadata Arcs, and recovered sources
/// may use composite coordinates. Authenticate both complete raw-record ranges
/// against their actual backing and region-local offsets before matching them.
/// This is preparation/validation work, never part of post-seal application.
pub(super) fn same_physical_source(
    a: &PersistentObjectRecordSource,
    b: &PersistentObjectRecordSource,
) -> Result<bool> {
    if a.location.record_len != b.location.record_len {
        return Ok(false);
    }
    if same_source(a, b) {
        return Ok(true);
    }
    let range = |source: &PersistentObjectRecordSource| {
        let location = &source.location;
        ensure!(
            location.data_offset < BLOCK_SIZE as u32
                && u64::from(location.data_block)
                    .checked_mul(BLOCK_SIZE as u64)
                    .and_then(|n| n.checked_add(u64::from(location.data_offset)))
                    == Some(location.data_record_offset),
            "moving RAM source coordinate fields disagree"
        );
        let mut len = None;
        source.mapped_source.with_mapped_slice(
            usize::try_from(location.data_record_offset)?,
            56,
            &mut |prefix| {
                ensure!(
                    prefix.len() == 56 && len.is_none(),
                    "invalid moving RAM prefix callback"
                );
                let outer = TxDataRecordHeader::from_bytes(&prefix[..24])?;
                let inner = super::object_heap::TxObjectHeader::read_from_prefix(&prefix[24..])?;
                ensure!(
                    u64::from(outer.payload_len) == location.record_len,
                    "moving RAM object body length mismatch"
                );
                len = Some(super::persist::gc_object_immutable_len(outer, inner)?);
                Ok(())
            },
        )?;
        let len = len.context("moving RAM source omitted prefix")?;
        source
            .mapped_source
            .storage_coordination_key_for_range(usize::try_from(location.data_record_offset)?, len)
    };
    Ok(match (range(a)?, range(b)?) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    })
}

fn source(
    reference: GcObjectRecordRef,
    mapped_source: Arc<dyn MappedRegionSource>,
) -> Result<PersistentObjectRecordSource> {
    reference.validate()?;
    ensure!(
        reference.region == 0 && reference.offset < BLOCK_SIZE as u32,
        "moving RAM install requires one region-local mapping"
    );
    // A GC reference covers immutable aux bytes; a mapped object location
    // still describes only its original application body.
    let data_record_offset = u64::from(reference.block)
        .checked_mul(BLOCK_SIZE as u64)
        .and_then(|n| n.checked_add(u64::from(reference.offset)))
        .context("moving RAM source offset overflow")?;
    let mut record_len = None;
    mapped_source.with_mapped_slice(usize::try_from(data_record_offset)?, 56, &mut |prefix| {
        ensure!(
            prefix.len() == 56 && record_len.is_none(),
            "invalid moving RAM source prefix callback"
        );
        let outer = TxDataRecordHeader::from_bytes(&prefix[..24])?;
        let inner = super::object_heap::TxObjectHeader::read_from_prefix(&prefix[24..])?;
        ensure!(
            super::persist::gc_object_immutable_len(outer, inner)? == reference.len as usize,
            "moving RAM source immutable length mismatch"
        );
        record_len = Some(u64::from(outer.payload_len));
        Ok(())
    })?;
    Ok(PersistentObjectRecordSource {
        mapped_source,
        location: PersistentObjectRecordLocation {
            data_block: reference.block,
            data_offset: reference.offset,
            data_record_offset,
            record_len: record_len.context("moving RAM source omitted object prefix")?,
        },
    })
}

#[derive(Debug)]
pub(crate) struct PreparedDirectMoveInstall {
    objects: PreparedDirectMoveObjects,
    heap: PreparedDirectMoveHeap,
    directory: PreparedDirectMoveDirectory,
}

/// Displaced mappings are retained until the caller drops this value OUTSIDE
/// publication/runtime locks. In particular no last backing Arc is released in
/// the installation callback. Dropping an uninstalled plan is also harmless.
#[derive(Debug)]
#[must_use = "retain displaced mappings until outside publication/runtime locks"]
pub(crate) struct DisplacedDirectMoveMetadata {
    _plan: PreparedDirectMoveInstall,
}

impl PreparedDirectMoveInstall {
    pub(crate) fn prepare(
        objects: &ObjectTable,
        runtime: &TransactionRegionRuntime,
        moves: &PreparedMovingEpoch,
    ) -> Result<Self> {
        runtime.validate_direct_move_install_admission()?;
        let mapped = moves.mapped_source();
        let mut mappings = Vec::new();
        mappings.try_reserve_exact(moves.records().len())?;
        for record in moves
            .records()
            .iter()
            .filter(|r| r.roles & super::persist::direct_move::MOVE_CURRENT != 0)
        {
            record.validate()?;
            mappings.push(DirectMoveMapping {
                expected: record.expected,
                replacement: record.replacement,
                kind: match record.kind {
                    6 => ObjectKind::Struct,
                    7 => ObjectKind::Array,
                    _ => bail!("moving RAM source is not a struct or array"),
                },
                expected_source: source(record.expected, mapped.clone())?,
                replacement_source: source(record.replacement, mapped.clone())?,
            });
        }
        Self::prepare_mappings(objects, runtime, &mappings)
    }

    fn prepare_mappings(
        objects: &ObjectTable,
        runtime: &TransactionRegionRuntime,
        mappings: &[DirectMoveMapping],
    ) -> Result<Self> {
        runtime.validate_direct_move_install_admission()?;
        let directory = runtime.prepare_direct_move_directory(mappings)?;
        let (local, heap) = objects.prepare_direct_move_objects(mappings)?;
        Ok(Self {
            objects: local,
            heap,
            directory,
        })
    }

    /// Call immediately before publication while the same owned exclusions and
    /// producer preparation remain held. No directory lock escapes this call.
    pub(crate) fn validate(
        &self,
        objects: &ObjectTable,
        runtime: &TransactionRegionRuntime,
    ) -> Result<()> {
        runtime.validate_direct_move_install_admission()?;
        self.directory.validate(runtime)?;
        objects.validate_direct_move_objects(&self.objects)?;
        self.heap.validate(&objects.heap)
    }

    /// Install only inside the accepted control publication's `install_local`
    /// callback, after runtime metadata locks. The caller must have validated
    /// this plan under continuously held sole-Store/GC/MVCC exclusion, with no
    /// object/heap/directory mutation since validation. All historical mapped
    /// record readers must have been rebased or released before preparation.
    /// No fallible work, callbacks, allocation or mapped reads occur here.
    pub(crate) unsafe fn apply(
        mut self,
        objects: &mut ObjectTable,
        runtime: &TransactionRegionRuntime,
    ) -> DisplacedDirectMoveMetadata {
        // The shared directory leaf is locked only now: preparing control
        // authority and its snapshots must never run under this leaf lock.
        self.directory.apply(runtime);
        // SAFETY: the caller maintains the exclusion documented above.
        unsafe { self.heap.apply(&mut objects.heap) };
        DisplacedDirectMoveMetadata { _plan: self }
    }
}

#[cfg(test)]
mod tests {
    use super::super::object_heap::{TxRecordHandle, encode_object_record_for_test};
    use super::super::persist::{PendingPublication, StreamPublisher, TxDurableLog};
    use super::super::{
        ObjectId, ObjectPayload, ObjectValue, PersistentObjectDirectoryEntry,
        PersistentRecoveredRecordLocation,
    };
    use super::*;
    use crate::runtime::vm::PackedGranuleDomain;
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Debug)]
    struct ReadGate {
        source: Arc<dyn MappedRegionSource>,
        blocked: AtomicBool,
        reads: AtomicUsize,
    }

    impl MappedRegionSource for ReadGate {
        fn storage_coordination_key_for_range(
            &self,
            offset: usize,
            len: usize,
        ) -> Result<
            Option<(
                crate::runtime::vm::block_region::StorageCoordinationKey,
                usize,
            )>,
        > {
            self.source.storage_coordination_key_for_range(offset, len)
        }

        fn with_mapped_slice(
            &self,
            offset: usize,
            len: usize,
            f: &mut dyn FnMut(&[u8]) -> Result<()>,
        ) -> Result<()> {
            assert!(
                !self.blocked.load(Ordering::Relaxed),
                "mapped read after RAM apply boundary"
            );
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.source.with_mapped_slice(offset, len, f)
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        _log: TxDurableLog,
        runtime: TransactionRegionRuntime,
        objects: ObjectTable,
        mapping: DirectMoveMapping,
        other_copy: DirectMoveMapping,
        gate: Arc<ReadGate>,
    }

    fn fixture(resident: bool, with_null_edge: bool) -> Fixture {
        // These tests exercise RAM staging with genuine native file mappings.
        // They deliberately do not mint a PreparedMovingEpoch or pretend that
        // fixture publications authorize physical retirement or a moving seal.
        let dir = tempfile::tempdir().unwrap();
        let runtime = TransactionRegionRuntime::default();
        let _fixture_attachment = runtime.attach_store_for_test();
        let mut log = TxDurableLog::create_file_backed_for_execution(
            &dir.path().join("mapping"),
            32,
            None,
            runtime.storage_execution_owner().unwrap(),
        )
        .unwrap();
        let mut values = vec![ObjectValue::I64(0x1234_5678)];
        if with_null_edge {
            values.push(ObjectValue::Ref(None));
        }
        let body = encode_object_record_for_test(42, 3, 1, &ObjectPayload::Struct(values)).unwrap();
        let record_len = body.len() as u64;
        let publication =
            PendingPublication::persistent_object(PackedGranuleDomain::TStruct, 42, 3, 1, body)
                .unwrap();
        let mut references = Vec::new();
        for txid in [8, 9, 10, 11] {
            let target = log.prepare_publication_target(&runtime).unwrap();
            let segment = runtime.acquire_log_segment().unwrap();
            let binding = target.bind(&runtime, segment, txid).unwrap().1;
            let marker = {
                let mut sink = log.bound_stream_sink(&binding).unwrap();
                // Each input is a distinct physical copy for RAM-installation
                // comparisons, with native framing but no relocation authority.
                let mut publisher = StreamPublisher::new(&mut sink, binding.stream_id(), txid)
                    .with_direct_chain(super::super::persist::DirectPublicationPlan {
                        timestamp: u64::from(txid),
                        ..Default::default()
                    });
                let marker = publisher
                    .publish_object_publication_before_commit(&publication)
                    .unwrap();
                publisher.publish_commit_lp(marker).unwrap();
                marker
            };
            references.push(
                log.describe_gc_object_source(PersistentRecoveredRecordLocation {
                    object_id: ObjectId { object_index: 42 },
                    version: 3,
                    data_block: marker.data_block,
                    data_offset: marker.data_offset,
                    record_len,
                })
                .unwrap(),
            );
        }
        let native = log
            .gc_page_reader()
            .unwrap()
            .with_region_view(0, |view| {
                view.mapped_region_source().context("native mapped fixture")
            })
            .unwrap();
        let gate = Arc::new(ReadGate {
            source: native,
            blocked: AtomicBool::new(false),
            reads: AtomicUsize::new(0),
        });
        let mapping = DirectMoveMapping {
            expected: references[0],
            replacement: references[1],
            kind: ObjectKind::Struct,
            expected_source: source(references[0], gate.clone()).unwrap(),
            replacement_source: source(references[1], gate.clone()).unwrap(),
        };
        let other_copy = DirectMoveMapping {
            expected: references[2],
            replacement: references[3],
            kind: ObjectKind::Struct,
            expected_source: source(references[2], gate.clone()).unwrap(),
            replacement_source: source(references[3], gate.clone()).unwrap(),
        };
        let mut objects = ObjectTable::default();
        if resident {
            runtime
                .install_persistent_object_directory_entries([PersistentObjectDirectoryEntry {
                    object_id: ObjectId { object_index: 42 },
                    kind: ObjectKind::Struct,
                    directory_version: 0,
                    record_version: 3,
                    type_layout_id: 1,
                    runtime_type_index: None,
                    record_source: Some(mapping.expected_source.clone()),
                }])
                .unwrap();
            let entry = runtime
                .persistent_object_directory_entry(ObjectId { object_index: 42 })
                .unwrap()
                .unwrap();
            objects
                .install_persistent_object_directory_entry(entry)
                .unwrap();
        }
        Fixture {
            _dir: dir,
            _log: log,
            runtime,
            objects,
            mapping,
            other_copy,
            gate,
        }
    }

    fn prepare(f: &Fixture) -> PreparedDirectMoveInstall {
        PreparedDirectMoveInstall::prepare_mappings(
            &f.objects,
            &f.runtime,
            core::slice::from_ref(&f.mapping),
        )
        .unwrap()
    }

    fn current(f: &Fixture) -> TxRecordHandle {
        f.objects.slots[42].as_ref().unwrap().current_record
    }

    #[test]
    fn prepared_native_mapping_discard_keeps_source_and_current_handle() {
        let f = fixture(true, false);
        let _store = f.runtime.attach_store_for_test();
        let _relocation = f.runtime.begin_direct_reference_relocation().unwrap();
        let _gc = f.runtime.begin_persistent_gc().unwrap();
        f.runtime.set_durable_gc_pending(true).unwrap();
        let handle = current(&f);
        let usage = f.objects.heap.usage();
        let plan = prepare(&f);
        plan.validate(&f.objects, &f.runtime).unwrap();
        drop(plan);
        assert_eq!(current(&f), handle);
        assert_eq!(f.objects.heap.usage().occupied_cells, usage.occupied_cells);
        assert!(same_source(
            &f.objects
                .heap
                .mapped_record_source(handle)
                .unwrap()
                .unwrap(),
            &f.mapping.expected_source
        ));
        f.objects.heap.record_bytes(handle).unwrap();
        let entry = f
            .runtime
            .persistent_object_directory_entry(ObjectId { object_index: 42 })
            .unwrap()
            .unwrap();
        assert!(same_source(
            entry.record_source.as_ref().unwrap(),
            &f.mapping.expected_source
        ));
    }

    #[test]
    fn prepared_native_mapping_apply_swaps_without_reads_and_removes_obsolete_cells() {
        let mut f = fixture(true, false);
        let obsolete = f
            .objects
            .heap
            .install_mapped_persistent_record_from_source(
                ObjectId { object_index: 42 },
                ObjectKind::Struct,
                3,
                1,
                &f.mapping.expected_source.mapped_source,
                &f.mapping.expected_source.location,
            )
            .unwrap();
        let _store = f.runtime.attach_store_for_test();
        let _relocation = f.runtime.begin_direct_reference_relocation().unwrap();
        let _gc = f.runtime.begin_persistent_gc().unwrap();
        f.runtime.set_durable_gc_pending(true).unwrap();
        let handle = current(&f);
        let before = f.objects.heap.usage();
        let plan = prepare(&f);
        plan.validate(&f.objects, &f.runtime).unwrap();
        let reads = f.gate.reads.load(Ordering::Relaxed);
        f.gate.blocked.store(true, Ordering::Relaxed);
        // SAFETY: real exclusive runtime permits remain held and there are no
        // MVCC/historical readers in this isolated native-mapping fixture.
        let displaced = unsafe { plan.apply(&mut f.objects, &f.runtime) };
        assert_eq!(reads, f.gate.reads.load(Ordering::Relaxed));
        assert_eq!(current(&f), handle);
        assert_eq!(
            f.objects.heap.usage().occupied_cells,
            before.occupied_cells - 1
        );
        assert_eq!(
            f.objects.heap.usage().mapped_records,
            before.mapped_records - 1
        );
        assert!(f.objects.heap.header(obsolete).is_err());
        assert!(same_source(
            &f.objects
                .heap
                .mapped_record_source(handle)
                .unwrap()
                .unwrap(),
            &f.mapping.replacement_source
        ));
        let entry = f
            .runtime
            .persistent_object_directory_entry(ObjectId { object_index: 42 })
            .unwrap()
            .unwrap();
        assert!(same_source(
            entry.record_source.as_ref().unwrap(),
            &f.mapping.replacement_source
        ));
        drop(displaced);
        assert_eq!(reads, f.gate.reads.load(Ordering::Relaxed));
    }

    #[test]
    fn prepared_native_mapping_rejects_slot_directory_and_owner_changes() {
        let mut f = fixture(true, false);
        let _store = f.runtime.attach_store_for_test();
        let _relocation = f.runtime.begin_direct_reference_relocation().unwrap();
        let _gc = f.runtime.begin_persistent_gc().unwrap();
        f.runtime.set_durable_gc_pending(true).unwrap();
        let plan = prepare(&f);
        f.objects.slots[42].as_mut().unwrap().version += 1;
        assert!(plan.validate(&f.objects, &f.runtime).is_err());
        f.objects.slots[42].as_mut().unwrap().version -= 1;
        assert!(plan.validate(&ObjectTable::default(), &f.runtime).is_err());
        assert!(
            plan.validate(&f.objects, &TransactionRegionRuntime::default())
                .is_err()
        );
        let expected = f
            .runtime
            .persistent_object_directory_entry(ObjectId { object_index: 42 })
            .unwrap()
            .unwrap();
        f.runtime
            .apply_committed_persistent_relocation(&expected, f.mapping.replacement_source.clone())
            .unwrap()
            .unwrap();
        assert!(plan.validate(&f.objects, &f.runtime).is_err());
    }

    #[test]
    fn prepared_native_direct_edges_do_not_materialize_absent_resident_slots() {
        let mut f = fixture(false, true);
        let _store = f.runtime.attach_store_for_test();
        let _relocation = f.runtime.begin_direct_reference_relocation().unwrap();
        let _gc = f.runtime.begin_persistent_gc().unwrap();
        f.runtime.set_durable_gc_pending(true).unwrap();
        let plan = prepare(&f);
        plan.validate(&f.objects, &f.runtime).unwrap();
        f.gate.blocked.store(true, Ordering::Relaxed);
        // SAFETY: same isolated exclusion as the native-mapping test above.
        let displaced = unsafe { plan.apply(&mut f.objects, &f.runtime) };
        assert_eq!(f.objects.heap.usage().occupied_cells, 0);
        assert_eq!(f.objects.slots.len(), 0);
        assert!(
            f.runtime
                .persistent_object_directory_entry(ObjectId { object_index: 42 })
                .unwrap()
                .is_none()
        );
        drop(displaced);
    }

    #[test]
    fn prepared_native_mapping_pairs_same_identity_by_exact_physical_source() {
        let mut f = fixture(true, false);
        let _store = f.runtime.attach_store_for_test();
        let _relocation = f.runtime.begin_direct_reference_relocation().unwrap();
        let _gc = f.runtime.begin_persistent_gc().unwrap();
        f.runtime.set_durable_gc_pending(true).unwrap();
        let handle = current(&f);
        assert_eq!(f.mapping.expected.object, f.other_copy.expected.object);
        assert_eq!(f.mapping.expected.version, f.other_copy.expected.version);
        // This exercises the RAM selector, not the narrower first producer's
        // authority policy. An opaque moving proof is never forged here.
        let mappings = [f.other_copy.clone(), f.mapping.clone()];
        let plan =
            PreparedDirectMoveInstall::prepare_mappings(&f.objects, &f.runtime, &mappings).unwrap();
        plan.validate(&f.objects, &f.runtime).unwrap();
        f.gate.blocked.store(true, Ordering::Relaxed);
        // SAFETY: same exclusive isolated fixture admission as above.
        let displaced = unsafe { plan.apply(&mut f.objects, &f.runtime) };
        assert_eq!(current(&f), handle);
        assert!(same_source(
            &f.objects
                .heap
                .mapped_record_source(handle)
                .unwrap()
                .unwrap(),
            &f.mapping.replacement_source
        ));
        let entry = f
            .runtime
            .persistent_object_directory_entry(ObjectId { object_index: 42 })
            .unwrap()
            .unwrap();
        assert!(same_source(
            entry.record_source.as_ref().unwrap(),
            &f.mapping.replacement_source
        ));
        drop(displaced);
    }

    #[test]
    fn prepared_native_mapping_authenticates_distinct_mapping_arcs() {
        let mut f = fixture(true, false);
        let alias = Arc::new(ReadGate {
            source: f.gate.source.clone(),
            blocked: AtomicBool::new(false),
            reads: AtomicUsize::new(0),
        });
        let original = f.mapping.expected_source.clone();
        f.mapping.expected_source.mapped_source = alias.clone();
        f.mapping.replacement_source.mapped_source = alias.clone();
        assert!(!same_source(&original, &f.mapping.expected_source));
        assert!(same_physical_source(&original, &f.mapping.expected_source).unwrap());
        assert!(!same_physical_source(&original, &f.mapping.replacement_source).unwrap());
        let _store = f.runtime.attach_store_for_test();
        let _relocation = f.runtime.begin_direct_reference_relocation().unwrap();
        let _gc = f.runtime.begin_persistent_gc().unwrap();
        f.runtime.set_durable_gc_pending(true).unwrap();
        let handle = current(&f);
        let plan = prepare(&f);
        plan.validate(&f.objects, &f.runtime).unwrap();
        f.gate.blocked.store(true, Ordering::Relaxed);
        alias.blocked.store(true, Ordering::Relaxed);
        // SAFETY: same isolated continuous exclusive admission as above.
        let displaced = unsafe { plan.apply(&mut f.objects, &f.runtime) };
        assert_eq!(current(&f), handle);
        assert!(same_source(
            &f.objects
                .heap
                .mapped_record_source(handle)
                .unwrap()
                .unwrap(),
            &f.mapping.replacement_source
        ));
        let entry = f
            .runtime
            .persistent_object_directory_entry(ObjectId { object_index: 42 })
            .unwrap()
            .unwrap();
        assert!(same_source(
            entry.record_source.as_ref().unwrap(),
            &f.mapping.replacement_source
        ));
        drop(displaced);
    }
}
