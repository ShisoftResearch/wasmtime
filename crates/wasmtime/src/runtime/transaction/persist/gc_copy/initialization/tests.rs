use super::*;
use crate::runtime::transaction::persist::{
    GC_RELOCATION_STREAM, GcObjectRecordRef, GcPublicationOrigin,
};
use crate::runtime::vm::block_region::{
    BlockRegionBackend, BlockRegionBackendView, FileBackedMemoryBlockRegion, MappedGcReadBackend,
    MappedRegionSource, PersistentGcRegion, RecoveredGcRecord, RegionChunk, StorageCoordinationKey,
    selected_known_fixture,
};
use crate::runtime::vm::{PackedGranuleDomain, TxLogEntry, TxLogEntryRole, pack_object_granule_id};
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

const BUDGETS: [ReadBudget; 3] = [
    ReadBudget { bytes: 1, work: 1 },
    ReadBudget { bytes: 56, work: 3 },
    ReadBudget {
        bytes: u64::MAX,
        work: u64::MAX,
    },
];

#[derive(Debug)]
struct CountedSource {
    source: Arc<dyn MappedRegionSource>,
    bytes: AtomicU64,
}
impl MappedRegionSource for CountedSource {
    fn storage_coordination_key(&self) -> Result<StorageCoordinationKey> {
        self.source.storage_coordination_key()
    }
    fn storage_coordination_key_for_range(
        &self,
        at: usize,
        len: usize,
    ) -> Result<Option<(StorageCoordinationKey, usize)>> {
        self.source.storage_coordination_key_for_range(at, len)
    }
    fn with_mapped_slice(
        &self,
        at: usize,
        len: usize,
        read: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        self.bytes.fetch_add(len as u64, Ordering::Relaxed);
        self.source.with_mapped_slice(at, len, read)
    }
}
struct CountedBackend<'a> {
    view: BlockRegionBackendView<'a>,
    source: Arc<CountedSource>,
}
impl BlockRegionBackend for CountedBackend<'_> {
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
    fn alloc_chunk(&mut self, _: usize) -> Result<RegionChunk> {
        bail!("read only")
    }
    fn read(&self, at: usize, len: usize) -> Result<Vec<u8>> {
        let mut result = None;
        self.source.with_mapped_slice(at, len, &mut |bytes| {
            result = Some(bytes.to_vec());
            Ok(())
        })?;
        result.context("missing mapped read")
    }
    fn write(&mut self, _: usize, _: &[u8]) -> Result<()> {
        bail!("read only")
    }
    fn flush(&self, _: usize, _: usize) -> Result<()> {
        bail!("read only")
    }
    fn fence(&self) -> Result<()> {
        bail!("read only")
    }
    fn mapped_region_source(&self) -> Option<Arc<dyn MappedRegionSource>> {
        Some(self.source.clone())
    }
}
fn reader(regions: &[&FileBackedMemoryBlockRegion]) -> (GcPageReader, Vec<Arc<CountedSource>>) {
    let mut mapped = Vec::new();
    let mut sources = Vec::new();
    for region in regions {
        let source = Arc::new(CountedSource {
            source: region.view().mapped_region_source().unwrap(),
            bytes: AtomicU64::new(0),
        });
        let backend = CountedBackend {
            view: region.view(),
            source: source.clone(),
        };
        mapped
            .push(MappedGcReadBackend::from_view(&BlockRegionBackendView::new(&backend)).unwrap());
        sources.push(source);
    }
    (GcPageReader::from_mapped_regions(mapped).unwrap(), sources)
}
fn bytes(sources: &[Arc<CountedSource>]) -> u64 {
    sources
        .iter()
        .map(|s| s.bytes.load(Ordering::Relaxed))
        .sum()
}
fn fixture(name: &str) -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let directory = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join(name), 32).unwrap();
    (directory, region)
}
fn append(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    object: u64,
    version: u32,
    txid: u32,
    committed: bool,
) {
    // No body exists at this address. Provenance capture must remain log-only,
    // even for an obsolete version that a current survivor does not need.
    let mut entry = TxLogEntry::new(
        pack_object_granule_id(PackedGranuleDomain::TStruct, object).unwrap(),
        version,
        (txid << 1) | u32::from(committed),
        u32::MAX - 1,
        32,
    );
    entry.set_data_block_generation(3).unwrap();
    entry.seal_crc32();
    let cursor = region.stream_cursor(stream);
    region.append_log_entry(cursor, entry).unwrap();
}
fn drain(
    cursor: &mut GcCopyContextCaptureCursor,
    sources: &[Arc<CountedSource>],
    budget: ReadBudget,
) -> Result<u64> {
    let mut unbounded = 0;
    for _ in 0..2_000_000 {
        let before = bytes(sources);
        let selecting = cursor.phase == Phase::Selection;
        let result = cursor.step(budget);
        let (calls, nanos) = cursor.take_unbounded_selection_progress();
        unbounded += calls;
        if calls == 0 {
            assert!(bytes(sources) - before <= budget.bytes);
        } else {
            assert!(<crate::runtime::transaction::SelectedGcFormat as crate::runtime::transaction::GcRecordFormat>::GC_MOVING_EPOCH);
            assert_eq!(calls, 1);
            assert!(nanos > 0);
        }
        let p = result?;
        assert!(p.bytes <= budget.bytes && p.work <= budget.work);
        if calls == 0 {
            let mapped_bytes = bytes(sources) - before;
            if selecting {
                // Selected carrier verification also charges canonical hashing
                // of owned bytes. ReadBudget covers bytes read OR decoded;
                // these charged bytes need not touch the mapped source again.
                assert!(mapped_bytes <= p.bytes);
            } else {
                assert_eq!(p.bytes, mapped_bytes);
            }
        }
        if p.done {
            assert!(
                cursor.global.is_empty()
                    && cursor.certificates.is_empty()
                    && cursor.names.is_empty()
            );
            return Ok(unbounded);
        }
        assert!(p.work > 0 || p.bytes > 0 || calls > 0);
    }
    panic!("finite copy-context capture did not finish");
}

#[test]
fn constructor_has_no_reads_and_incomplete_finish_has_no_context() {
    let (_directory, region) = fixture("empty");
    let (reader, sources) = reader(&[&region]);
    let cursor = GcCopyContextCaptureCursor::new(reader).unwrap();
    assert_eq!(bytes(&sources), 0);
    assert!(cursor.finish().is_err());
}

#[test]
fn genesis_all_versions_and_empty_region_match_old_capture_at_every_budget_without_bodies() {
    let (_a, mut a) = fixture("ordinary");
    let (_b, b) = fixture("empty-middle");
    let (_c, mut c) = fixture("last");
    append(&mut a, 7, 42, 1, 1, true);
    append(&mut a, 7, 42, 2, 2, true);
    append(&mut a, 8, 43, 1, 1, false);
    append(&mut c, 9, 44, 3, 1, true);
    let (ordinary_reader, _) = reader(&[&a, &b, &c]);
    let old = ordinary_reader.capture_copy_context().unwrap();
    assert_eq!(old.ordinary.len(), 3);
    assert_eq!(old.ordinary[0].len(), 2);
    assert!(old.ordinary[1].is_empty());
    for budget in BUDGETS {
        let (reader, sources) = reader(&[&a, &b, &c]);
        let mut cursor = GcCopyContextCaptureCursor::new(reader).unwrap();
        assert_eq!(drain(&mut cursor, &sources, budget).unwrap(), 0);
        let captured = cursor.finish().unwrap();
        assert!(captured.selection().selected().is_none());
        assert_eq!(captured.selection().inventories().len(), 3);
        let (context, selection) = captured.into_parts();
        assert_eq!(context.ordinary, old.ordinary);
        assert_eq!(selection.inventories()[2].scope.region, 2);
    }
}

#[test]
fn dead_equal_version_global_conflict_is_not_hidden_by_newer_version() {
    for cross_region in [false, true] {
        let (_a, mut a) = fixture("first");
        let (_b, mut b) = fixture("second");
        append(&mut a, 7, 42, 1, 1, true);
        append(&mut a, 7, 42, 2, 2, true);
        if cross_region {
            append(&mut b, 7, 42, 1, 1, true);
        } else {
            append(&mut a, 8, 42, 1, 1, true);
        }
        let (legacy_reader, _) = reader(&[&a, &b]);
        assert!(legacy_reader.capture_copy_context().is_err());
        for budget in BUDGETS {
            let (reader, sources) = reader(&[&a, &b]);
            let mut cursor = GcCopyContextCaptureCursor::new(reader).unwrap();
            assert!(drain(&mut cursor, &sources, budget).is_err());
            assert!(cursor.step(budget).is_err());
            assert!(cursor.finish().is_err());
        }
    }
}

#[test]
fn selected_known_and_born_streams_reuse_one_selection_and_match_old_context() {
    let (_directory, mut region, old) = selected_known_fixture();
    let old = Arc::new(old);
    let policy = region.prepare_append_policy(old.clone(), 0).unwrap();
    region.install_append_policy(policy).unwrap();
    region.refresh_from_image().unwrap();
    append(&mut region, 7, 42, 1, 1, true);
    append(&mut region, 8, 43, 2, 1, true);
    append(&mut region, 8, 43, 3, 2, false);
    let (legacy_reader, _) = reader(&[&region]);
    let legacy = legacy_reader.capture_copy_context().unwrap();
    for budget in BUDGETS {
        let (reader, sources) = reader(&[&region]);
        let mut cursor = GcCopyContextCaptureCursor::new(reader).unwrap();
        let unbounded = drain(&mut cursor, &sources, budget).unwrap();
        assert_eq!(
            unbounded,
            u64::from(<crate::runtime::transaction::SelectedGcFormat as crate::runtime::transaction::GcRecordFormat>::GC_MOVING_EPOCH)
        );
        let captured = cursor.finish().unwrap();
        let selected = captured.selection().selected().unwrap();
        let scope = captured.selection().inventories()[0].scope;
        assert!(core::ptr::eq(
            selected.inventory(scope).unwrap(),
            captured.selection().inventories()[0].as_ref()
        ));
        let (context, _) = captured.into_parts();
        assert_eq!(context.ordinary, legacy.ordinary);
        assert_eq!(
            context.max_serial(GcCopyScope {
                incarnation_high: scope.incarnation_high,
                incarnation_low: scope.incarnation_low,
                region: 0,
            }),
            legacy.max_serial(GcCopyScope {
                incarnation_high: scope.incarnation_high,
                incarnation_low: scope.incarnation_low,
                region: 0,
            })
        );
    }
}

#[test]
fn disposal_removes_one_origin_or_empty_region_per_unit() {
    let (_directory, mut region) = fixture("dispose");
    for version in 1..=4 {
        append(&mut region, 7, 42, version, version, true);
    }
    let (reader, sources) = reader(&[&region]);
    let mut cursor = GcCopyContextCaptureCursor::new(reader).unwrap();
    drain(&mut cursor, &sources, BUDGETS[2]).unwrap();
    let (mut context, _) = cursor.finish().unwrap().into_parts();
    for expected in (0..4).rev() {
        assert!(context.discard_one());
        assert_eq!(context.ordinary[0].len(), expected);
    }
    assert!(context.discard_one());
    assert!(context.ordinary.is_empty());
    assert!(!context.discard_one());
}

fn certificate(region: &FileBackedMemoryBlockRegion) -> GcCopyCertificate {
    let inc = region.view().storage_incarnation().unwrap();
    let initial = GcObjectRecordRef {
        incarnation_high: inc.high,
        incarnation_low: inc.low,
        region: 0,
        chunk: u32::MAX - 2,
        block: u32::MAX - 2,
        generation: 1,
        offset: 32,
        len: 64,
        object: 42,
        version: 7,
        layout: 19,
        checksum: 1234,
    };
    GcCopyCertificate {
        serial: 3,
        epoch: 5,
        predecessor_serial: 0,
        kind: PackedGranuleDomain::TStruct as u32,
        origin: GcPublicationOrigin {
            stream: 3,
            txid: 8,
            final_log_block: 6,
            final_log_generation: 2,
            final_log_sequence: 9,
            final_log_entry: 10,
            publication_ordinal: 11,
            initial,
        },
        expected: initial,
        replacement: if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            initial
        } else {
            GcObjectRecordRef {
                chunk: u32::MAX - 1,
                block: u32::MAX - 1,
                ..initial
            }
        },
    }
}

fn append_certificate(
    region: &mut FileBackedMemoryBlockRegion,
    certificate: GcCopyCertificate,
    txid: u32,
) {
    let bytes = RecoveredGcRecord {
        stream_id: GC_RELOCATION_STREAM,
        txid,
        epoch: certificate.epoch,
        sequence: certificate.serial,
        payload: certificate.encode().unwrap().to_vec(),
    }
    .encode()
    .unwrap();
    let data = region.stream_cursor(0x4000_0000 | GC_RELOCATION_STREAM);
    let at = region.append_data_record(data, &bytes).unwrap();
    let mut entry = TxLogEntry::new(
        certificate.epoch,
        txid,
        (txid << 1) | 1,
        at.data_block,
        at.data_offset,
    );
    entry.set_role(TxLogEntryRole::Gc);
    entry
        .set_data_block_generation(region.view().block_meta(at.data_block).unwrap().generation)
        .unwrap();
    entry.seal_crc32();
    let log = region.stream_cursor(GC_RELOCATION_STREAM);
    region.append_log_entry(log, entry).unwrap();
}

#[test]
fn real_certificate_index_matches_legacy_or_preserves_direct_refusal_without_body_reads() {
    let (_directory, mut region) = fixture("certificates");
    let first = certificate(&region);
    append_certificate(&mut region, first, 1);
    let last = if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        first
    } else {
        let next = GcCopyCertificate {
            serial: 9,
            predecessor_serial: first.serial,
            expected: first.replacement,
            replacement: GcObjectRecordRef {
                chunk: u32::MAX - 3,
                block: u32::MAX - 3,
                ..first.replacement
            },
            ..first
        };
        append_certificate(&mut region, next, 2);
        next
    };
    let (legacy_reader, _) = reader(&[&region]);
    let legacy = legacy_reader.capture_copy_context();
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        assert!(
            format!("{:#}", legacy.as_ref().unwrap_err()).contains("direct survivor witnesses")
        );
    }
    for budget in BUDGETS {
        let (reader, sources) = reader(&[&region]);
        let mut cursor = GcCopyContextCaptureCursor::new(reader).unwrap();
        let result = drain(&mut cursor, &sources, budget);
        if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            assert!(format!("{:#}", result.unwrap_err()).contains("direct survivor witnesses"));
            assert!(cursor.finish().is_err());
        } else {
            result.unwrap();
            let (context, _) = cursor.finish().unwrap().into_parts();
            assert_eq!(
                context
                    .committed_current_copy(last.replacement, last.kind)
                    .unwrap(),
                Some(last)
            );
            assert_eq!(
                context.max_serial(GcCopyScope::of(last.expected)),
                legacy
                    .as_ref()
                    .unwrap()
                    .max_serial(GcCopyScope::of(last.expected))
            );
        }
    }
}

#[test]
fn physical_certificate_order_cannot_be_repaired_by_sorted_admission() {
    let (_directory, mut region) = fixture("out-of-order");
    let first = certificate(&region);
    let later = if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        GcCopyCertificate { serial: 9, ..first }
    } else {
        GcCopyCertificate {
            serial: 9,
            predecessor_serial: first.serial,
            expected: first.replacement,
            replacement: GcObjectRecordRef {
                chunk: u32::MAX - 3,
                block: u32::MAX - 3,
                ..first.replacement
            },
            ..first
        }
    };
    if !matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        // Sorting would make this particular chain admissible. The physical
        // reader must reject its reversed commit order before that can happen.
        assert!(GcCopyContext::from_scans(vec![BTreeMap::new()], vec![first, later]).is_ok());
    }
    append_certificate(&mut region, later, 1);
    append_certificate(&mut region, first, 2);
    let (legacy_reader, _) = reader(&[&region]);
    assert!(legacy_reader.capture_copy_context().is_err());
    for budget in BUDGETS {
        let (reader, sources) = reader(&[&region]);
        let mut cursor = GcCopyContextCaptureCursor::new(reader).unwrap();
        let error = drain(&mut cursor, &sources, budget).unwrap_err();
        let message = format!("{error:#}");
        assert!(if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            message.contains("direct survivor witnesses")
        } else {
            message.contains("monotonic commit order")
        });
        assert!(cursor.finish().is_err());
    }
}
