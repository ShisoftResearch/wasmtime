//! Differential complete-result tests with actual mapped reads counted, including
//! bootstrap fixed metadata, carrier CRC, provisional endpoints and replay.
use super::*;
use crate::runtime::transaction::durable_gc::ReadBudget;
use crate::runtime::vm::block_region::{
    BlockRegionBackend, MappedRegionSource, RegionChunk, StorageCoordinationKey,
};
use crate::runtime::vm::pack_object_granule_id;
use core::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug)]
struct CountedSource {
    inner: Arc<dyn MappedRegionSource>,
    bytes: AtomicU64,
}
impl MappedRegionSource for CountedSource {
    fn storage_coordination_key(&self) -> Result<StorageCoordinationKey> {
        self.inner.storage_coordination_key()
    }
    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        self.bytes.fetch_add(len as u64, Ordering::Relaxed);
        self.inner.with_mapped_slice(offset, len, f)
    }
}
struct CountedView<'a> {
    view: BlockRegionBackendView<'a>,
    source: Arc<CountedSource>,
}
impl BlockRegionBackend for CountedView<'_> {
    fn mapped_region_source(&self) -> Option<Arc<dyn MappedRegionSource>> {
        Some(self.source.clone())
    }
    fn block_size(&self) -> usize {
        self.view.block_size()
    }
    fn num_blocks(&self) -> usize {
        self.view.num_blocks()
    }
    fn bytes_len(&self) -> usize {
        self.view.bytes_len()
    }
    fn line_mark_count(&self) -> usize {
        0
    }
    fn read(&self, at: usize, len: usize) -> Result<Vec<u8>> {
        let mut result = None;
        self.source.with_mapped_slice(at, len, &mut |b| {
            result = Some(b.to_vec());
            Ok(())
        })?;
        result.context("no fixture slice")
    }
    fn alloc_chunk(&mut self, _: usize) -> Result<RegionChunk> {
        bail!("read-only fixture")
    }
    fn write(&mut self, _: usize, _: &[u8]) -> Result<()> {
        bail!("read-only fixture")
    }
    fn flush(&self, _: usize, _: usize) -> Result<()> {
        bail!("read-only fixture")
    }
    fn fence(&self) -> Result<()> {
        bail!("read-only fixture")
    }
}
fn counted(region: &FileBackedMemoryBlockRegion) -> (GcPageReader, Arc<CountedSource>) {
    let view = region.view();
    let source = Arc::new(CountedSource {
        inner: view.mapped_region_source().unwrap(),
        bytes: AtomicU64::new(0),
    });
    let backend = CountedView {
        view,
        source: source.clone(),
    };
    (
        GcPageReader::from_region_view(&BlockRegionBackendView::new(&backend)).unwrap(),
        source,
    )
}
const BUDGETS: [ReadBudget; 4] = [
    ReadBudget { bytes: 1, work: 1 },
    ReadBudget { bytes: 56, work: 1 },
    ReadBudget { bytes: 56, work: 7 },
    ReadBudget {
        bytes: u64::MAX,
        work: u64::MAX,
    },
];
fn drain(region: &FileBackedMemoryBlockRegion, budget: ReadBudget) -> Result<ControlSelection> {
    let (reader, source) = counted(region);
    let mut cursor = SelectedControlCursor::new(reader, 0)?;
    assert_eq!(
        source.bytes.load(Ordering::Relaxed),
        0,
        "constructor scanned source"
    );
    for _ in 0..5_000_000 {
        let before = source.bytes.load(Ordering::Relaxed);
        let result = cursor.step(budget);
        let actual = source.bytes.load(Ordering::Relaxed) - before;
        assert!(
            actual <= budget.bytes,
            "actual read bytes {actual} exceed {}",
            budget.bytes
        );
        match result {
            Ok(p) => {
                // The shared carrier verifier also charges canonical hashing
                // of owned bytes. Every actual source read must be covered;
                // owned hashing may consume allowance without another read.
                assert!(actual <= p.bytes, "unaccounted source read");
                assert!(p.work <= budget.work && p.bytes <= budget.bytes);
                assert!(p.work != 0 || p.done, "selection stopped making progress");
                if p.done {
                    return cursor.finish();
                }
            }
            Err(error) => {
                let before = source.bytes.load(Ordering::Relaxed);
                assert!(cursor.step(budget).is_err());
                assert_eq!(
                    source.bytes.load(Ordering::Relaxed),
                    before,
                    "poisoned cursor reread source"
                );
                assert!(cursor.finish().is_err());
                return Err(error);
            }
        }
    }
    panic!("selection failed to terminate");
}
fn assert_same(old: &ValidatedControlBundle, new: &ValidatedControlBundle) {
    assert_eq!(old.envelope, new.envelope);
    assert_eq!(old.contract, new.contract);
    assert_eq!(old.floors, new.floors);
    #[cfg(feature = "transaction-address-offset")]
    assert_eq!(
        old.chain_members().collect::<Vec<_>>(),
        new.chain_members().collect::<Vec<_>>(),
    );
    assert_eq!(
        old.copies
            .iter()
            .map(|c| (c.certificate, c.batch))
            .collect::<Vec<_>>(),
        new.copies
            .iter()
            .map(|c| (c.certificate, c.batch))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        old.roots
            .iter()
            .map(|r| (r.key, r.version, &r.roots))
            .collect::<Vec<_>>(),
        new.roots
            .iter()
            .map(|r| (r.key, r.version, &r.roots))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        old.sizes
            .iter()
            .map(|r| (r.instance, r.memory, r.version, r.pages))
            .collect::<Vec<_>>(),
        new.sizes
            .iter()
            .map(|r| (r.instance, r.memory, r.version, r.pages))
            .collect::<Vec<_>>()
    );
    assert_eq!(old.replay_streams.len(), new.replay_streams.len());
    for (key, a) in &old.replay_streams {
        let b = &new.replay_streams[key];
        assert_eq!(
            (
                a.scope,
                a.stream,
                a.batch,
                a.kind,
                a.baseline_commits,
                &a.log_entry_counts
            ),
            (
                b.scope,
                b.stream,
                b.batch,
                b.kind,
                b.baseline_commits,
                &b.log_entry_counts
            )
        );
    }
}
// Parser-isolated carried authority: the covered ordinary body can already
// be absent. TABLE carries a physical GCRL2 relocation; OFFSET carries GCIP1
// original==expected==replacement. Neither format reopens covered object bytes
// during selected semantic admission, so no fabricated DIRECT body is needed.
fn selected_certificate(region: &FileBackedMemoryBlockRegion) -> GcCopyCertificate {
    let certificate = carried_certificate(region);
    #[cfg(feature = "transaction-address-offset")]
    let certificate = GcCopyCertificate {
        replacement: certificate.expected,
        ..certificate
    };
    certificate
}
fn selected_closed_payloads(region: &FileBackedMemoryBlockRegion) -> Vec<ControlPayload> {
    let mut values = payloads(region);
    if let ControlPayload::CaptureContract(c) = &mut values[0] {
        c.streams[0].state = CapturedStreamState::Closed(ControlCut {
            scope: c.regions[0],
            stream: 7,
            closed: ControlLogPosition {
                block: 80,
                generation: 0,
                sequence: 0,
                entry: 1,
            },
            final_txid: 1,
            application_commits: 1,
            next_object_data_sequence: 3,
            next_undo_data_sequence: 5,
            resume: ControlResume::FullyRetiredEmpty {
                next_log_sequence: 1,
            },
        });
    }
    if let ControlPayload::Floors(f) = &mut values[1] {
        f.application_commits = 1;
    }
    let certificate = selected_certificate(region);
    certificate.validate().unwrap();
    #[cfg(feature = "transaction-address-offset")]
    values.push(carried_chain_member(certificate));
    values.push(ControlPayload::Copy(certificate.encode().unwrap()));
    values
}

#[test]
fn selected_semantic_closure_large_root_and_carried_origin_matches_legacy_all_budgets() {
    let (_dir, mut region) = fixture();
    let mut values = selected_closed_payloads(&region);
    if let ControlPayload::Floors(f) = &mut values[1] {
        f.next_object_id = 10000;
    }
    values.push(ControlPayload::Table {
        instance: None,
        table: 17,
        element: 0,
        version: 8,
        roots: (1..=5000).collect(),
    });
    publish(&mut region, values);
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let old = ValidatedControlBundle::read_selected_legacy(&reader, 0)
        .unwrap()
        .unwrap();
    for budget in BUDGETS {
        let selection = drain(&region, budget).unwrap();
        let selected = selection.selected().unwrap();
        assert_same(&old, selected);
        assert_eq!(selection.inventories().len(), 1);
        assert!(Arc::ptr_eq(
            &selection.inventories()[0],
            selected.inventories.values().next().unwrap()
        ));
    }
}
#[test]
fn selected_semantic_closure_floor_namespace_and_obsolete_copy_conflicts_fail_all_budgets() {
    for fault in 0..5 {
        let (_dir, mut region) = fixture();
        let mut values = selected_closed_payloads(&region);
        match fault {
            0 => {
                if let ControlPayload::Floors(f) = &mut values[1] {
                    f.application_commits += 1;
                }
            }
            1 => values.push(ControlPayload::Table {
                instance: None,
                table: 7,
                element: 0,
                version: 1,
                roots: vec![100],
            }),
            2 => {
                if let ControlPayload::Floors(f) = &mut values[1] {
                    f.next_copy_serial = 1;
                }
            }
            3 => {
                let mut c = selected_certificate(&region);
                c.serial = 2;
                c.origin.txid = 7;
                values.push(ControlPayload::Copy(c.encode().unwrap()));
            }
            _ => {
                if let ControlPayload::CaptureContract(c) = &mut values[0] {
                    c.streams.push(genesis(c.regions[0], 0x1fff_fffe));
                }
            }
        }
        publish(&mut region, values);
        let reader = GcPageReader::from_region_view(&region.view()).unwrap();
        assert!(
            ValidatedControlBundle::read_selected_legacy(&reader, 0).is_err(),
            "oracle fault {fault}"
        );
        for budget in BUDGETS {
            assert!(drain(&region, budget).is_err(), "fault {fault}");
        }
    }
}
#[test]
fn selected_semantic_closure_no_head_is_cohort_inventory_and_incomplete_grants_nothing() {
    let (_dir, region) = fixture();
    let (reader, _) = counted(&region);
    assert!(
        SelectedControlCursor::new(reader, 0)
            .unwrap()
            .finish()
            .is_err()
    );
    for budget in BUDGETS {
        let selection = drain(&region, budget).unwrap();
        assert!(selection.selected().is_none());
        assert_eq!(selection.inventories().len(), 1);
    }
}
#[test]
fn selected_semantic_closure_newest_bad_envelope_never_falls_back() {
    let (_dir, mut region) = fixture();
    let values = payloads(&region);
    publish(&mut region, values);
    let id = ControlBatchId {
        scope: scope(&region),
        serial: 3,
        nonce: 8,
    };
    let (envelope, _) = ControlBatchAccumulator::new(id).unwrap().finish().unwrap();
    append(
        &mut region,
        GC_CONTROL_STREAM,
        2,
        3,
        3,
        envelope.encode().unwrap(),
    );
    for budget in BUDGETS {
        assert!(drain(&region, budget).is_err());
    }
}

fn raw_entry(region: &mut FileBackedMemoryBlockRegion, stream: u32, mut entry: TxLogEntry) -> u32 {
    entry.seal_crc32();
    let cursor = region.stream_cursor(stream);
    let block = region.append_log_entry(cursor, entry).unwrap();
    region.flush_log_block(block).unwrap();
    region.fence().unwrap();
    block
}
fn object_entry(region: &mut FileBackedMemoryBlockRegion, stream: u32, object: u64, version: u32) {
    let logical = pack_object_granule_id(PackedGranuleDomain::TStruct, object).unwrap();
    let mut entry = TxLogEntry::new(logical, version, (version << 1) | 1, 110, 32);
    entry.set_role(TxLogEntryRole::TObjectPub);
    raw_entry(region, stream, entry);
}
#[test]
fn selected_semantic_closure_ordinary_all_versions_conflict_before_latest() {
    let (_dir, mut region) = fixture();
    // Bodies are deliberately absent: this gate validates actual ordinary
    // publication identity, never materializes an obsolete object body.
    object_entry(&mut region, 8, 41, 1);
    object_entry(&mut region, 9, 41, 1);
    object_entry(&mut region, 10, 41, 2);
    let values = payloads(&region);
    publish(&mut region, values);
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    assert!(ValidatedControlBundle::read_selected_legacy(&reader, 0).is_err());
    for budget in BUDGETS {
        assert!(drain(&region, budget).is_err());
    }
}
#[test]
fn selected_semantic_closure_valid_ordinary_suffix_and_born_stream_match_legacy() {
    let (_dir, mut region) = fixture();
    object_entry(&mut region, 7, 41, 1);
    object_entry(&mut region, 8, 41, 2);
    let values = payloads(&region);
    publish(&mut region, values);
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let old = ValidatedControlBundle::read_selected_legacy(&reader, 0)
        .unwrap()
        .unwrap();
    for budget in BUDGETS {
        assert_same(&old, drain(&region, budget).unwrap().selected().unwrap());
    }
}
#[test]
fn selected_semantic_closure_provisional_abandoned_endpoint_is_raw_validated() {
    for fault in 0..4 {
        let (_dir, mut region) = fixture();
        let mut entry = TxLogEntry::new(1, 1, 2, 110, 32);
        entry.set_role(TxLogEntryRole::TMemoryUndo);
        let block = raw_entry(&mut region, 7, entry);
        let generation = region.view().block_meta(block).unwrap().generation;
        let mut values = payloads(&region);
        if let ControlPayload::CaptureContract(c) = &mut values[0] {
            c.streams[0].state = CapturedStreamState::Abandoned(AbandonedStream {
                endpoint: CapturedEndpoint {
                    last_log: Some(ControlLogPosition {
                        block,
                        generation,
                        sequence: 0,
                        entry: if fault == 1 { 0 } else { 1 },
                    }),
                    next_log_sequence: 1,
                    next_object_data_sequence: 0,
                    next_undo_data_sequence: 0,
                    application_commits: 0,
                    next_txid: if fault == 2 { 1 } else { 2 },
                },
                last_committed: None,
            });
        }
        publish(&mut region, values);
        if fault == 3 {
            let at = block as usize * BLOCK_SIZE
                + size_of::<super::super::super::super::super::durable_log::LogBlockHeader>();
            let mut bytes = region.view().read(at, size_of::<TxLogEntry>()).unwrap();
            bytes[0] ^= 1;
            region.write(at, &bytes).unwrap();
        }
        let reader = GcPageReader::from_region_view(&region.view()).unwrap();
        let oracle = ValidatedControlBundle::read_selected_legacy(&reader, 0);
        assert_eq!(oracle.is_ok(), fault == 0, "oracle fault {fault}");
        for budget in BUDGETS {
            assert_eq!(drain(&region, budget).is_ok(), fault == 0, "fault {fault}");
        }
    }
}
#[test]
fn selected_semantic_closure_rejects_oversized_envelope_with_byte_one_reads() {
    let (_dir, mut region) = fixture();
    let values = payloads(&region);
    publish(&mut region, values);
    append(&mut region, GC_CONTROL_STREAM, 2, 3, 3, vec![0; 65536]);
    for budget in BUDGETS {
        assert!(drain(&region, budget).is_err());
    }
}

#[test]
fn selected_bootstrap_attempts_report_exact_physical_bytes_at_one() {
    let (_dir, mut region) = fixture();
    let values = payloads(&region);
    publish(&mut region, values);
    let inventory = super::super::super::attempts::inventory(&region.view(), 0).unwrap();
    let (reader, source) = counted(&region);
    let mut cursor = ControlAttemptCursor::default();
    let budget = ReadBudget { bytes: 1, work: 1 };
    loop {
        let before = source.bytes.load(Ordering::Relaxed);
        let p = reader
            .with_region_view(0, |view| cursor.step_ranged(view, &inventory, budget))
            .unwrap();
        assert_eq!(p.bytes, source.bytes.load(Ordering::Relaxed) - before);
        assert!(p.bytes <= 1 && p.work <= 1);
        if p.done {
            break;
        }
    }
    let attempts = cursor.finish().unwrap();
    let before = source.bytes.load(Ordering::Relaxed);
    let mut seals = ControlSealCursor::from_attempts(attempts);
    while !seals.step_authenticated(0, 1).unwrap() {}
    assert_eq!(
        source.bytes.load(Ordering::Relaxed),
        before,
        "seal reduction reread metadata"
    );
    assert!(seals.latest().unwrap().is_some());
}

#[test]
fn selected_semantic_closure_each_closed_resume_and_required_tail_at_byte_one() {
    for mode in 0..4 {
        let (_dir, mut region) = fixture();
        let block = raw_entry(&mut region, 7, TxLogEntry::new(1, 1, 3, 110, 32));
        let generation = region.view().block_meta(block).unwrap().generation;
        let tail = if mode != 3 {
            Some(region.alloc_log_block(7, 1).unwrap())
        } else {
            None
        };
        let tail_position = ControlLogPosition {
            block: tail.unwrap_or(111),
            generation: 0,
            sequence: 1,
            entry: 0,
        };
        let mut values = payloads(&region);
        if let ControlPayload::CaptureContract(c) = &mut values[0] {
            let closed = ControlLogPosition {
                block,
                generation,
                sequence: 0,
                entry: 1,
            };
            c.streams[0].state = CapturedStreamState::Closed(ControlCut {
                scope: c.regions[0],
                stream: 7,
                closed,
                final_txid: 1,
                application_commits: 1,
                next_object_data_sequence: 0,
                next_undo_data_sequence: 0,
                resume: match mode {
                    0 => ControlResume::RetainedBoundary(closed),
                    2 => ControlResume::FullyRetiredEmpty {
                        next_log_sequence: 1,
                    },
                    _ => ControlResume::RetiredThroughBlock {
                        first_retained: tail_position,
                    },
                },
            });
        }
        if let ControlPayload::Floors(f) = &mut values[1] {
            f.application_commits = 1;
        }
        publish(&mut region, values);
        let reader = GcPageReader::from_region_view(&region.view()).unwrap();
        let oracle = ValidatedControlBundle::read_selected_legacy(&reader, 0);
        assert_eq!(oracle.is_ok(), mode != 3, "mode {mode}");
        for budget in BUDGETS {
            assert_eq!(drain(&region, budget).is_ok(), mode != 3, "mode {mode}");
        }
    }
}
#[test]
fn selected_semantic_closure_pgc_provisional_role_and_epoch_are_checked_in_raw_pass() {
    for fault in 0..3 {
        let (_dir, mut region) = fixture();
        let mut entry = TxLogEntry::new(if fault == 1 { 2 } else { 1 }, 1, 2, 110, 32);
        entry.set_role(if fault == 2 {
            TxLogEntryRole::TMemoryUndo
        } else {
            TxLogEntryRole::Gc
        });
        let block = raw_entry(&mut region, PAGED_GC_STREAM, entry);
        let generation = region.view().block_meta(block).unwrap().generation;
        let mut values = payloads(&region);
        if let ControlPayload::CaptureContract(c) = &mut values[0] {
            c.dependencies = CaptureDependencyPolicy::RetainImmutableLayouts;
            c.streams.push(CapturedStream {
                scope: c.regions[0],
                stream: PAGED_GC_STREAM,
                state: CapturedStreamState::SupersededPrefix(MaintenancePrefix {
                    endpoint: CapturedEndpoint {
                        last_log: Some(ControlLogPosition {
                            block,
                            generation,
                            sequence: 0,
                            entry: 1,
                        }),
                        next_log_sequence: 1,
                        next_object_data_sequence: 0,
                        next_undo_data_sequence: 0,
                        application_commits: 0,
                        next_txid: 2,
                    },
                    resume: MaintenanceResume::EmptyFrontier,
                    replacement: MaintenanceReplacement::Pgc { through_epoch: 1 },
                }),
            });
            c.streams.sort_by_key(|s| (s.scope, s.stream));
        }
        publish(&mut region, values);
        let reader = GcPageReader::from_region_view(&region.view()).unwrap();
        assert_eq!(
            ValidatedControlBundle::read_selected_legacy(&reader, 0).is_ok(),
            fault == 0,
            "oracle fault {fault}"
        );
        for budget in BUDGETS {
            assert_eq!(drain(&region, budget).is_ok(), fault == 0, "fault {fault}");
        }
    }
}
