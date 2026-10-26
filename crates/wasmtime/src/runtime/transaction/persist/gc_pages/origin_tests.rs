//! Mapped-reader provenance tests. These fixtures provide log metadata only;
//! every object address is deliberately outside its mapped storage region.

use super::*;
use crate::runtime::vm::block_region::{BLOCK_SIZE, FileBackedMemoryBlockRegion};
use crate::runtime::vm::{PackedGranuleDomain, TxLogEntry, pack_object_granule_id};

fn object_entry(object: u64, version: u32, txid: u32, final_lp: bool) -> TxLogEntry {
    let mut entry = TxLogEntry::new(
        pack_object_granule_id(PackedGranuleDomain::TStruct, object).unwrap(),
        version,
        (txid << 1) | u32::from(final_lp),
        u32::MAX,
        u32::MAX - 1,
    );
    entry.set_data_block_generation(19).unwrap();
    entry.seal_crc32();
    entry
}

fn write_log(region: &mut FileBackedMemoryBlockRegion, stream: u32, entries: &[TxLogEntry]) -> u32 {
    let block = region.alloc_log_block(stream, 0).unwrap();
    let mut header = region.view().log_block_header(block).unwrap();
    header.entry_count = u32::try_from(entries.len()).unwrap();
    let header_bytes = header.as_bytes();
    let base = block as usize * BLOCK_SIZE;
    region.write(base, &header_bytes).unwrap();
    for (i, entry) in entries.iter().enumerate() {
        let mut bytes = [0; 32];
        bytes[..8].copy_from_slice(&entry.logical_id.to_le_bytes());
        for (i, field) in [
            entry.version,
            entry.tx_meta,
            entry.data_block,
            entry.data_offset,
            entry.crc32,
            entry.entry_meta,
        ]
        .into_iter()
        .enumerate()
        {
            bytes[8 + i * 4..12 + i * 4].copy_from_slice(&field.to_le_bytes());
        }
        region
            .write(base + header_bytes.len() + i * bytes.len(), &bytes)
            .unwrap();
    }
    block
}

fn reader(regions: &[&FileBackedMemoryBlockRegion]) -> GcPageReader {
    GcPageReader {
        regions: regions
            .iter()
            .map(|region| MappedGcReadBackend::from_view(&region.view()).unwrap())
            .collect(),
    }
}

#[test]
fn gc_page_reader_origins_keep_equal_object_versions_separate_across_mapped_regions() {
    let directory = tempfile::tempdir().unwrap();
    let mut first =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("first"), 32).unwrap();
    let mut second =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("second"), 32).unwrap();
    let mut root = object_entry(0, 1, 4, false);
    root.logical_id = (PackedGranuleDomain::TGlobal as u64) << 60;
    root.seal_crc32();
    let first_entry = object_entry(2, 5, 4, true);
    let second_entry = object_entry(2, 5, 11, true);
    let first_block = write_log(&mut first, 7, &[root, first_entry]);
    let second_block = write_log(&mut second, 8, &[second_entry]);
    let capture = reader(&[&first, &second]);
    assert_eq!(capture.region_count().unwrap(), 2);
    let origins = capture.capture_ordinary_copy_origins().unwrap();
    assert_eq!(origins.len(), 2);
    for (index, region, stream, txid, ordinal, block, entry_index, expected_entry) in [
        (0, &first, 7, 4, 1, first_block, 1, first_entry),
        (1, &second, 8, 11, 0, second_block, 0, second_entry),
    ] {
        assert_eq!(origins[index].keys().copied().collect::<Vec<_>>(), [(2, 5)]);
        let origin = origins[index][&(2, 5)];
        assert_eq!(origin.region, index as u32);
        assert_eq!(origin.entry, expected_entry);
        assert_eq!(origin.publication.txid, txid);
        assert_eq!(origin.publication.ordinal, ordinal);
        assert_eq!(origin.publication.final_lp.stream, stream);
        assert_eq!(origin.publication.final_lp.block, block);
        assert_eq!(origin.publication.final_lp.entry, entry_index);
        assert_eq!(origin.position, origin.publication.final_lp);
        assert_eq!(
            origin.publication.final_lp.generation,
            region.view().block_meta(block).unwrap().generation
        );
        assert_eq!(
            origin.publication.final_lp.incarnation,
            region.view().storage_incarnation().unwrap()
        );
        assert_eq!(origin.entry.data_block, u32::MAX);
        assert_eq!(origin.entry.data_offset, u32::MAX - 1);
        assert_eq!(origin.entry.data_block_generation(), 19);
    }
    assert_ne!(
        origins[0][&(2, 5)].publication.final_lp.incarnation,
        origins[1][&(2, 5)].publication.final_lp.incarnation
    );
    // Reader mappings keep the captured log storage alive independently.
    drop(first);
    drop(second);
    assert_eq!(capture.capture_ordinary_copy_origins().unwrap(), origins);
}

#[test]
fn gc_page_reader_origins_preserve_empty_region_slots_and_ignore_reserved_streams_and_tail() {
    let directory = tempfile::tempdir().unwrap();
    let empty =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("empty"), 32).unwrap();
    let mut populated =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("populated"), 32)
            .unwrap();
    let accepted = object_entry(2, 5, 4, true);
    write_log(
        &mut populated,
        7,
        &[
            object_entry(90, 999, 3, false), // Abandoned before transaction 4.
            accepted,
            object_entry(2, 999, 5, false), // Uncommitted higher version.
            object_entry(77, 999, 5, false), // Uncommitted new identity.
        ],
    );
    for reserved in [
        PAGED_GC_STREAM,
        GC_COPY_STREAM,
        GC_RELOCATION_STREAM,
        0x1fff_fffa, // Removed directory stream remains excluded, never replayed.
        0x1fff_fffe, // Other reserved GC control stream.
        0x4000_0007, // Nonapplication data-stream namespace.
        0x8000_0007, // Nonapplication undo-stream namespace.
    ] {
        assert!(!is_application_log_stream(reserved));
        // If filtering happened after scanning, this corrupt log entry would
        // fail the call. Reserved-stream payloads are not ordinary origins.
        let mut ignored = object_entry(2, 5, 4, true);
        ignored.crc32 ^= 1;
        write_log(&mut populated, reserved, &[ignored]);
    }
    let origins = reader(&[&empty, &populated])
        .capture_ordinary_copy_origins()
        .unwrap();
    assert_eq!(origins.len(), 2);
    assert!(origins[0].is_empty());
    assert_eq!(origins[1].keys().copied().collect::<Vec<_>>(), [(2, 5)]);
    assert_eq!(origins[1][&(2, 5)].region, 1);
    assert_eq!(origins[1][&(2, 5)].entry, accepted);
    assert_eq!(origins[1][&(2, 5)].publication.txid, 4);
    let reversed = reader(&[&populated, &empty])
        .capture_ordinary_copy_origins()
        .unwrap();
    assert_eq!(reversed.len(), 2);
    assert!(reversed[1].is_empty());
    assert_eq!(reversed[0][&(2, 5)].region, 0);
    assert_eq!(reversed[0][&(2, 5)].entry, accepted);
}

#[test]
fn gc_page_reader_origins_empty_reader_has_no_region_slots() {
    let capture = reader(&[]);
    assert_eq!(capture.region_count().unwrap(), 0);
    assert!(capture.capture_ordinary_copy_origins().unwrap().is_empty());
}
