//! Crash cuts through DAX linear payload growth. Each cut stops growth before
//! one durable metadata store; everything stored earlier stays in the file, as
//! after a power cut once the preceding fence completed. The image is then
//! reopened through the production linear-payload load and repair.
//!
//! A cut is a prefix of the store sequence. Within one step the stores are to
//! distinct atomic words that recovery judges one by one (roll forward below
//! the committed extent, roll back above it), so the prefixes cover the
//! per-word outcomes the unfenced subsets of a step can produce.
use super::*;
use std::collections::BTreeSet;

fn marker(block: usize) -> [u8; 8] {
    (0xd0_0000_0000_u64 + block as u64).to_le_bytes()
}

fn payload_start(region: &DaxPmemBlockRegion) -> usize {
    reserved_metadata_blocks(region.num_blocks()).unwrap()
}

fn write_markers(region: &mut DaxPmemBlockRegion, blocks: std::ops::Range<usize>) {
    let start = payload_start(region);
    for block in blocks {
        let offset = (start + block) * BLOCK_SIZE + 8;
        region.write(offset, &marker(block)).unwrap();
        region.flush(offset, 8).unwrap();
    }
    region.fence().unwrap();
}

fn assert_markers(region: &DaxPmemBlockRegion, blocks: std::ops::Range<usize>) {
    let start = payload_start(region);
    for block in blocks {
        let bytes = region.read((start + block) * BLOCK_SIZE + 8, 8).unwrap();
        assert_eq!(bytes, marker(block), "payload block {block} lost its data");
    }
}

fn payload_blocks(region: &mut DaxPmemBlockRegion, minimum: usize) -> usize {
    // Validates every block of the chunk: same start, same extent.
    region
        .existing_payload_chunk_from_image(minimum)
        .unwrap()
        .map_or(0, |chunk| chunk.block_count())
}

#[test]
fn dax_linear_payload_growth_survives_a_cut_before_every_durable_store() {
    for (from, to) in [(0, 2), (1, 3), (3, 6)] {
        let mut outcomes = BTreeSet::new();
        let mut cut = 0;
        loop {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("payload");
            let completed;
            {
                let mut region =
                    DaxPmemBlockRegion::create_research_linear_path_for_test(path.clone(), from)
                        .unwrap();
                write_markers(&mut region, 0..from);
                DAX_GROWTH_CUT.with(|c| c.set(Some(cut)));
                let result = region.grow_linear_payload_to_blocks(to);
                DAX_GROWTH_CUT.with(|c| c.set(None));
                completed = match result {
                    Ok(grown) => {
                        assert!(grown.is_some());
                        true
                    }
                    Err(error) => {
                        assert!(
                            format!("{error:#}").contains("injected power cut"),
                            "{from}->{to} cut {cut}: {error:#}"
                        );
                        false
                    }
                };
            }

            let mut region =
                DaxPmemBlockRegion::open_research_linear_path_for_test(path.clone(), from).unwrap();
            let recovered = payload_blocks(&mut region, from);
            assert!(
                recovered == from || recovered == to,
                "{from}->{to} cut {cut}: recovered {recovered} blocks"
            );
            if completed {
                assert_eq!(recovered, to, "completed growth must be durable");
            }
            outcomes.insert(recovered);
            assert_markers(&region, 0..from);
            // Pages a growth exposes read as zero, rolled back or not.
            let start = payload_start(&region);
            for block in from..recovered {
                assert_eq!(
                    region.read((start + block) * BLOCK_SIZE, BLOCK_SIZE).unwrap(),
                    vec![0; BLOCK_SIZE],
                    "{from}->{to} cut {cut}: grown block {block} is not zero"
                );
            }

            // The recovered image grows again and survives another reopen.
            region.grow_linear_payload_to_blocks(to).unwrap();
            write_markers(&mut region, from..to);
            drop(region);
            let mut region =
                DaxPmemBlockRegion::open_research_linear_path_for_test(path.clone(), to).unwrap();
            assert_eq!(payload_blocks(&mut region, to), to);
            assert_markers(&region, 0..to);
            assert_eq!(
                std::fs::metadata(&path).unwrap().len() as usize,
                region.num_blocks() * BLOCK_SIZE
            );

            if completed {
                break;
            }
            cut += 1;
        }
        assert!(
            outcomes.contains(&from) && outcomes.contains(&to),
            "{from}->{to}: cuts never produced both outcomes: {outcomes:?}"
        );
        eprintln!("{from}->{to}: {cut} cut points, outcomes {outcomes:?}");
    }
}

#[test]
fn dax_reopen_takes_the_header_block_count_over_a_longer_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("payload");
    let blocks;
    {
        let mut region =
            DaxPmemBlockRegion::create_research_linear_path_for_test(path.clone(), 2).unwrap();
        write_markers(&mut region, 0..2);
        blocks = region.num_blocks();
    }
    // A growth extended the file, then lost power before the header word.
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(((blocks + 3) * BLOCK_SIZE) as u64).unwrap();
    drop(file);

    let mut region = DaxPmemBlockRegion::open_research_linear_path_for_test(path.clone(), 2).unwrap();
    assert_eq!(region.num_blocks(), blocks);
    assert_eq!(region.bytes_len(), blocks * BLOCK_SIZE);
    assert_eq!(payload_blocks(&mut region, 2), 2);
    assert_markers(&region, 0..2);
    // Growth reuses the existing tail rather than shrinking the file.
    region.grow_linear_payload_to_blocks(4).unwrap();
    write_markers(&mut region, 2..4);
    drop(region);
    let mut region = DaxPmemBlockRegion::open_research_linear_path_for_test(path, 4).unwrap();
    assert_eq!(payload_blocks(&mut region, 4), 4);
    assert_markers(&region, 0..4);
}
