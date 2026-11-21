//! Region-local evacuation must not follow the application's selected region.
use super::tests::{begin_copy, finish_copy, layout, publish_object, validated};
use super::*;
use crate::runtime::transaction::persist_region_set::MultiRegionDurableLogBackend;
use crate::runtime::vm::block_region::{
    FileBackedMemoryBlockRegion, capture_copy_certificates, discover_streams,
    recover_region_with_region_index,
};

fn open(paths: &[std::path::PathBuf]) -> TxDurableLog {
    let regions = paths
        .iter()
        .map(|path| FileBackedMemoryBlockRegion::open_for_test(path).unwrap())
        .collect();
    // This backend deliberately selects region zero for application writes.
    TxDurableLog::with_backend(
        MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(regions).unwrap(),
    )
}

#[test]
fn gc_copy_region_one_publication_stays_local_when_application_selects_zero() {
    let directory = tempfile::tempdir().unwrap();
    let paths = vec![directory.path().join("zero"), directory.path().join("one")];
    drop(TxDurableLog::create_file_backed(&paths[0], 64).unwrap());
    let mut original = TxDurableLog::create_file_backed(&paths[1], 64).unwrap();
    layout(&mut original);
    let location = publish_object(&mut original, 1, 1);
    let mut source = original.describe_gc_object_source(location).unwrap();
    source.region = 1;
    drop(original);
    let mut log = open(&paths);
    let origins = log
        .gc_page_reader()
        .unwrap()
        .capture_ordinary_copy_origins()
        .unwrap();
    let origin = origins[1][&(1, 1)]
        .bind(source, PackedGranuleDomain::TStruct as u32)
        .unwrap();
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        let before = paths
            .iter()
            .map(std::fs::read)
            .collect::<std::io::Result<Vec<_>>>()
            .unwrap();
        let proof = validated(&log, source).unwrap();
        let error = log.begin_gc_object_copy(proof).err().unwrap();
        assert!(error.to_string().contains("without Store root authority"));
        let invalid = GcCopyCertificate {
            serial: 1,
            epoch: 1,
            predecessor_serial: 0,
            kind: PackedGranuleDomain::TStruct as u32,
            origin,
            expected: source,
            replacement: source,
        };
        assert!(
            invalid
                .validate()
                .unwrap_err()
                .to_string()
                .contains("one native region")
        );
        assert_eq!(
            paths
                .iter()
                .map(std::fs::read)
                .collect::<std::io::Result<Vec<_>>>()
                .unwrap(),
            before
        );
        for region in [0, 1] {
            assert!(
                log.log_entries_for_region_for_test(region, GC_RELOCATION_STREAM)
                    .is_empty()
            );
        }
        drop(log);
        // The same physical source is a valid local original in its own native
        // file. It may yield GCIP1, while standalone copying still cannot move it.
        source.region = 0;
        let mut local = TxDurableLog::open_file_backed(&paths[1]).unwrap();
        super::tests::assert_copy_refused_without_effects(&mut local, source);
        return;
    }
    let mut copy = begin_copy(&mut log, source);
    assert_eq!(copy.destination.region, 1);
    while !log.gc_copy_object_step(&mut copy, 32).unwrap() {}
    let (replacement, _) = finish_copy(&mut log, &mut copy);
    let certificate = GcCopyCertificate {
        serial: 1,
        epoch: 1,
        predecessor_serial: 0,
        kind: PackedGranuleDomain::TStruct as u32,
        origin,
        expected: source,
        replacement,
    };
    let source_proof = validated(&log, source).unwrap();
    let replacement_proof = validated(&log, replacement).unwrap();
    log.publish_gc_copy_certificate(certificate, &source_proof, &replacement_proof)
        .unwrap();
    assert!(
        log.log_entries_for_region_for_test(0, GC_RELOCATION_STREAM)
            .is_empty()
    );
    assert_eq!(
        log.log_entries_for_region_for_test(1, GC_RELOCATION_STREAM)
            .len(),
        1
    );
    drop(log);
    // Verify actual persisted LP/body identity after closing every writer.
    for (index, path) in paths.iter().enumerate() {
        let region = FileBackedMemoryBlockRegion::open_for_test(path).unwrap();
        let view = region.view();
        let certificates =
            capture_copy_certificates(&view, index as u32, &discover_streams(&view).unwrap())
                .unwrap();
        if index == 0 {
            assert!(certificates.is_empty());
        } else {
            assert_eq!(certificates, vec![certificate]);
            let recovered = recover_region_with_region_index(
                &view,
                region.load_type_layout_metadata().unwrap(),
                crate::runtime::vm::RecoveryOptions::default(),
                1,
            )
            .unwrap();
            let objects = recovered
                .materialize_reachable_objects_with_roots(&[1])
                .unwrap();
            assert_eq!(objects.len(), 1);
            assert_eq!(objects[0].data_block, replacement.block);
            assert_eq!(objects[0].data_offset, replacement.offset);
        }
    }
}

#[test]
fn gc_copy_invalid_region_rejects_before_gc_publication() {
    let directory = tempfile::tempdir().unwrap();
    let paths = vec![directory.path().join("zero"), directory.path().join("one")];
    for path in &paths {
        drop(TxDurableLog::create_file_backed(path, 64).unwrap());
    }
    let mut log = open(&paths);
    assert!(
        log.storage
            .append_gc_record_in_region(2, GC_RELOCATION_STREAM, 1, 1, 1, &[1])
            .is_err()
    );
    for region in [0, 1] {
        assert!(
            log.log_entries_for_region_for_test(region, GC_RELOCATION_STREAM)
                .is_empty()
        );
    }
}
