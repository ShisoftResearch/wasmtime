use super::*;

#[test]
fn shadow_aliases_partial_words_and_no_snapshot_resurrection() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("scratch");
    let mut mapping = new_file_backed_mapping(path.clone(), 4096, false)?;
    let sim = unsafe { Controller::attach(&path)? };
    let alias_path = dir.path().join("hard-link");
    std::fs::hard_link(&path, &alias_path)?;
    let alias = open_existing_file_backed_mapping(alias_path)?;
    mapping.write(0, &[1; 64])?;
    mapping.flush(0, 1)?;
    assert_eq!(sim.pending_words(), 8);
    mapping.write(0, &[2; 64])?;
    alias.with_mapped_slice(0, 8, &mut |bytes| {
        assert_eq!(bytes, &[2; 8]);
        Ok(())
    })?;
    alias.flush(0, 1)?;
    sim.drain_word(8)?; // newer snapshot first
    sim.drain_word(0)?; // stale snapshot cannot resurrect value 1
    assert!(mapping.remap_len(8192).is_err());
    assert!(sim.restore().is_err());
    drop(mapping);
    assert!(sim.restore().is_err());
    drop(alias);
    sim.restore()?;
    let bytes = std::fs::read(&path)?;
    assert_eq!(&bytes[..8], &[2; 8]);
    assert_eq!(&bytes[8..64], &[0; 56]);
    Ok(())
}

#[test]
fn fences_and_lost_ack_and_unregistered_files() -> Result<()> {
    for failure in [Failure::Before, Failure::After] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("scratch");
        let mut mapping = new_file_backed_mapping(path.clone(), 4096, false)?;
        let sim = unsafe { Controller::attach(&path)? };
        let mut unrelated = new_file_backed_mapping(dir.path().join("other"), 4096, false)?;
        unrelated.write(0, &[9])?;
        unrelated.flush(0, 1)?;
        unrelated.fence_all()?;
        assert_eq!(sim.events(), 0);
        mapping.write(0, &[7; 8])?;
        mapping.flush(0, 8)?;
        sim.arm(1, failure);
        assert!(mapping.fence_data().is_err());
        assert!(mapping.fence_all().is_err());
        drop(mapping);
        sim.restore()?;
        let expected = if matches!(failure, Failure::After) {
            7
        } else {
            0
        };
        assert_eq!(&std::fs::read(&path)?[..8], &[expected; 8]);
    }
    Ok(())
}

#[test]
fn spontaneous_eviction_samples_current_unflushed_bytes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("scratch");
    let mut mapping = new_file_backed_mapping(path.clone(), 4096, false)?;
    let sim = unsafe { Controller::attach(&path)? };
    mapping.write(0, &[1; 8])?;
    mapping.flush(0, 8)?;
    mapping.write(0, &[3; 8])?;
    sim.evict_word(&mapping, 0)?;
    mapping.fence_all()?; // old flushed snapshot must not overwrite eviction
    drop(mapping);
    sim.restore()?;
    assert_eq!(&std::fs::read(&path)?[..8], &[3; 8]);
    Ok(())
}

#[test]
fn flush_failure_before_or_after_snapshot_and_arbitrary_drain() -> Result<()> {
    for timing in [Failure::Before, Failure::After] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("scratch");
        let mut mapping = new_file_backed_mapping(path.clone(), 4096, false)?;
        let sim = unsafe { Controller::attach(&path)? };
        mapping.write(0, &[7; 64])?;
        sim.arm(1, timing);
        assert!(mapping.flush(17, 1).is_err());
        if matches!(timing, Failure::After) {
            assert_eq!(sim.pending_words(), 8);
            sim.drain_word(2)?;
        } else {
            assert_eq!(sim.pending_words(), 0);
        }
        drop(mapping);
        sim.restore()?;
        let bytes = std::fs::read(&path)?;
        let mut expected = [0; 64];
        if matches!(timing, Failure::After) {
            expected[16..24].fill(7);
        }
        assert_eq!(&bytes[..64], &expected);
    }
    Ok(())
}

#[test]
fn metadata_reuse_word_cuts_preserve_generation_across_two_recoveries() -> Result<()> {
    // A three-block framed extent exercises suffix-only Free(g+1) conversion
    // and body staging while another span can retain a Retired(g) gate.
    for event in 1..=8 {
        for timing in [Failure::Before, Failure::After] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("reuse");
            let start;
            {
                let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 32)?;
                start = region.alloc_data_chunk((1 << 30) | 1, 0, BLOCK_SIZE * 2)?;
                assert_eq!(region.block_metas[start as usize].chunk_blocks, 3);
                region.retire_chunk_for_gc(start, BlockKind::ObjectData)?;
                region.fence()?;
            }
            let sim = unsafe { Controller::attach(&path)? };
            {
                let mut region = FileBackedMemoryBlockRegion::open_for_test(&path)?;
                sim.arm(event, timing);
                assert!(
                    region
                        .alloc_data_chunk((1 << 30) | 2, 0, BLOCK_SIZE * 2)
                        .is_err(),
                    "reuse cut {event} {timing:?} not reached"
                );
                // Prefer a suffix gate/body word, rather than a convenient head.
                let mut registry = registry().lock().unwrap();
                let s = registry.get_mut(&sim.key).unwrap();
                let gate = BLOCK_SIZE + (start as usize + 1) * BlockMeta::BYTE_LEN;
                if let Some(index) = s.pending.iter().position(|w| w.offset == gate) {
                    s.drain(index)?;
                } else if !s.pending.is_empty() {
                    s.drain(s.pending.len() - 1)?;
                }
            }
            for _ in 0..2 {
                sim.restore()?;
                let region = FileBackedMemoryBlockRegion::open_for_test(&path)
                    .with_context(|| format!("reuse cut {event} {timing:?}"))?;
                let metas = &region.block_metas[start as usize..start as usize + 3];
                assert!(metas.windows(2).all(|pair| pair[0] == pair[1]));
                if metas[0].state()? != BlockState::Retired {
                    assert_eq!(metas[0].generation, 1);
                }
            }
            sim.restore()?;
            let mut region = FileBackedMemoryBlockRegion::open_for_test(&path)?;
            let next = region.alloc_data_chunk((1 << 30) | 3, 0, BLOCK_SIZE * 2)?;
            if next == start {
                assert_eq!(region.block_metas[start as usize].generation, 1);
            }
        }
    }
    Ok(())
}
