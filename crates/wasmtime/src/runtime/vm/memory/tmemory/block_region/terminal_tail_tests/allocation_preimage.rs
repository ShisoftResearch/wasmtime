use super::*;

#[cfg(unix)]
#[test]
fn stale_allocation_dax_alias_preserves_live_header() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("dax-stale-allocation");
    let mapping = DaxPmemMapping {
        mapping: FileBackedMapping::new_path(path.clone(), 32 * BLOCK_SIZE).unwrap(),
        persist: PersistEngine::for_mode(PersistenceMode::ResearchPretendDaxPmem).unwrap(),
        require_fsdax: false,
    };
    let mut stale = DaxPmemBlockRegion::with_mapping(mapping, 32).unwrap();
    stale.initialize_region_image().unwrap();
    let mapping = DaxPmemMapping {
        mapping: FileBackedMapping::open_existing_path(path).unwrap(),
        persist: PersistEngine::for_mode(PersistenceMode::ResearchPretendDaxPmem).unwrap(),
        require_fsdax: false,
    };
    let mut writer = DaxPmemBlockRegion::with_mapping(mapping, stale.num_blocks()).unwrap();
    writer.load_region_image().unwrap();
    let cursor = writer.stream_cursor(DATA_STREAM);
    let live = writer.append_data_record(cursor, &record()).unwrap();
    writer.flush_data_chunk(live.chunk_start_block).unwrap();
    writer.fence().unwrap();
    let header = writer.data_chunk_header(live.chunk_start_block).unwrap();
    let image = writer.read(0, writer.bytes_len()).unwrap();
    let cached = stale.block_metas.clone();
    assert!(
        stale
            .alloc_data_chunk_for_kind(0x4000_0008, 0, BlockKind::ObjectData, 64)
            .is_err()
    );
    assert_eq!(stale.block_metas, cached);
    assert_eq!(writer.read(0, writer.bytes_len()).unwrap(), image);
    stale.refresh_from_image().unwrap();
    let next = stale
        .alloc_data_chunk_for_kind(0x4000_0008, 0, BlockKind::ObjectData, 64)
        .unwrap();
    assert_ne!(next, live.chunk_start_block);
    assert_eq!(
        writer.data_chunk_header(live.chunk_start_block).unwrap(),
        header
    );
}

#[test]
fn stale_allocation_late_span_generation_checked_before_ram_reservation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("late-span");
    let mut stale = FileBackedMemoryBlockRegion::create_for_test(&path, 64).unwrap();
    let mut writer = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let start = reserved_metadata_blocks(stale.num_blocks()).unwrap();
    let late = start + 16;
    let mut changed = writer.block_meta(late as u32).unwrap();
    changed.generation += 1;
    writer.write_block_meta(late, changed).unwrap();
    writer.flush_block_meta_range(late, 1).unwrap();
    writer.fence().unwrap();
    let image = writer.read(0, writer.bytes_len()).unwrap();
    let cached = stale.block_metas.clone();
    let entries = stale
        .block_entries
        .iter()
        .map(|e| (e.used, e.list_num))
        .collect::<Vec<_>>();
    {
        let _measurement = io_measurement::begin();
        let error = stale
            .alloc_data_chunk(DATA_STREAM, 0, 16 * BLOCK_SIZE)
            .unwrap_err();
        assert!(error.to_string().contains("stale"), "{error}");
        assert_no_file_writes();
    }
    assert_eq!(stale.block_metas, cached);
    assert_eq!(
        stale
            .block_entries
            .iter()
            .map(|e| (e.used, e.list_num))
            .collect::<Vec<_>>(),
        entries
    );
    assert_eq!(writer.read(0, writer.bytes_len()).unwrap(), image);
}
