use super::super::super::undo_recovery::test_support as support;
use super::*;
use crate::runtime::transaction::type_layout::PersistentTypeKind;
use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;
use crate::runtime::vm::memory::tmemory::metadata::type_layout_metadata_start_block;

fn drain(
    cursor: &mut RetainedLayoutInputsCursor,
    sources: &[Arc<support::CountingSource>],
    budget: ReadBudget,
) -> Result<()> {
    for _ in 0..20_000 {
        let before = support::bytes(sources);
        let result = cursor.step(budget);
        let observed = support::bytes(sources) - before;
        assert!(observed <= budget.bytes);
        let progress = result?;
        assert_eq!(progress.bytes, observed);
        assert!(progress.work <= budget.work);
        if progress.done {
            return Ok(());
        }
        assert!(progress.bytes > 0 || progress.work > 0);
    }
    panic!("layout preparation did not finish")
}

#[test]
fn fresh_layout_inputs_match_full_loader_with_exact_reads_and_no_padding_access() {
    let dir = tempfile::tempdir().unwrap();
    let mut regions = (0..2)
        .map(|i| {
            FileBackedMemoryBlockRegion::create_for_test(&dir.path().join(i.to_string()), 32)
                .unwrap()
        })
        .collect::<Vec<_>>();
    for (index, region) in regions.iter_mut().enumerate() {
        for alias in 0..20 {
            region
                .append_type_layout_metadata(&PersistentTypeLayout::Scalar {
                    id: TypeLayoutId::new(100 + index as u32 * 20 + alias).unwrap(),
                    fingerprint: 42,
                    kind: PersistentTypeKind::Extern,
                })
                .unwrap();
        }
    }
    let expected = regions
        .iter()
        .map(|r| r.load_type_layout_metadata().unwrap().encode_all().unwrap())
        .collect::<Vec<_>>();
    for budget in [
        ReadBudget {
            bytes: 1,
            work: 128,
        },
        ReadBudget { bytes: 56, work: 1 },
        ReadBudget {
            bytes: u64::MAX,
            work: u64::MAX,
        },
    ] {
        let (reader, sources) = support::reader(&[&regions[0], &regions[1]]);
        for (index, r) in regions.iter().enumerate() {
            let at = type_layout_metadata_start_block(r.view().num_blocks()).unwrap() as usize
                * BLOCK_SIZE;
            let prefix = r.read(at, 4).unwrap();
            let len = u32::from_le_bytes(prefix.try_into().unwrap()) as usize;
            sources[index].forbid(at + 4 + len, BLOCK_SIZE - 4 - len);
        }
        let before = support::bytes(&sources);
        let mut cursor = RetainedLayoutInputsCursor::new(reader).unwrap();
        assert_eq!(
            support::bytes(&sources),
            before,
            "constructor must not scan"
        );
        drain(&mut cursor, &sources, budget).unwrap();
        let inputs = cursor.finish().unwrap();
        assert_eq!(inputs.len(), 2);
        for (input, expected) in inputs.iter().zip(&expected) {
            assert_eq!(&input.type_layouts.encode_all().unwrap(), expected);
        }
    }
}

#[test]
fn fresh_layout_inputs_reject_the_same_corrupt_schema_as_full_loader() {
    for fault in 0..3 {
        let dir = tempfile::tempdir().unwrap();
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("schema"), 32).unwrap();
        region
            .append_type_layout_metadata(&PersistentTypeLayout::Scalar {
                id: TypeLayoutId::new(100).unwrap(),
                fingerprint: 42,
                kind: PersistentTypeKind::Extern,
            })
            .unwrap();
        let at = type_layout_metadata_start_block(region.view().num_blocks()).unwrap() as usize
            * BLOCK_SIZE;
        match fault {
            0 => region
                .write(at, &(BLOCK_SIZE as u32).to_le_bytes())
                .unwrap(),
            1 => region.write(at + 4, &[0xff; 4]).unwrap(),
            2 => {
                let mut header =
                    RegionHeader::from_bytes(&region.read(0, size_of::<RegionHeader>()).unwrap())
                        .unwrap();
                header.num_descs = 2;
                region.write(0, &header.as_bytes()).unwrap();
            }
            _ => unreachable!(),
        }
        assert!(region.load_type_layout_metadata().is_err());
        let (reader, sources) = support::reader(&[&region]);
        let mut cursor = RetainedLayoutInputsCursor::new(reader).unwrap();
        assert!(
            drain(
                &mut cursor,
                &sources,
                ReadBudget {
                    bytes: 1,
                    work: 128
                }
            )
            .is_err()
        );
        assert!(cursor.finish().is_err(), "failed input cannot escape");
    }
}

#[test]
fn incomplete_layout_inputs_do_not_escape() {
    let dir = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("schema"), 32).unwrap();
    let (reader, sources) = support::reader(&[&region]);
    let before = support::bytes(&sources);
    let cursor = RetainedLayoutInputsCursor::new(reader).unwrap();
    assert!(cursor.finish().is_err());
    assert_eq!(support::bytes(&sources), before);
}
