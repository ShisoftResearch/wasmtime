use super::*;

#[cfg(unix)]
#[test]
fn stale_allocation_dax_alias_resyncs_around_live_header() {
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
    // The stale handle re-reads the arena the writer changed and allocates
    // around the live chunk, leaving its header intact.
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
fn stale_allocation_late_span_generation_resynced_before_ram_reservation() {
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
    // The changed generation moved the arena's version: the stale handle
    // re-reads it before reserving, so its allocation stages from the
    // durable generation rather than its stale copy.
    stale
        .alloc_data_chunk(DATA_STREAM, 0, 16 * BLOCK_SIZE)
        .unwrap();
    for block in 0..stale.num_blocks() {
        assert_eq!(
            stale.block_metas[block],
            stale.current_block_meta(u32::try_from(block).unwrap()).unwrap(),
            "block {block}"
        );
    }
    assert!(stale.block_metas[late].generation >= changed.generation);
}
