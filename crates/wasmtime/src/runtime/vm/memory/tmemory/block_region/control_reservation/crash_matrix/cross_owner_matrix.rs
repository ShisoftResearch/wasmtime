//! TRG5 activation matrix across old inactive descriptor body contents.
//! All old Retired gates must already be durable Free at the new generation.
//! Free decoding ignores those inactive bodies; only new Active identities
//! anchor activation repair. These 78 synthetic images exercise decoding and
//! repair, not reachable writer cuts: once Active is durable, its entire staged
//! extent body must already be durable too. Each image is reopened twice while
//! preserving selected recovery authority. Actual word cuts are tested separately.
use super::*;

fn owner(kind: BlockKind, base: u32) -> u32 {
    match kind {
        BlockKind::Log => base,
        BlockKind::ObjectData => 0x4000_0000 | base,
        BlockKind::LinearUndo => 0x8000_0000 | base,
        _ => unreachable!(),
    }
}
fn empty_header(seed: &ImageSeed, bytes: &mut [u8], at: usize, count: usize, kind: BlockKind) {
    let stream = owner(kind, 7);
    let state = seed.image.streams.get(&stream).copied().unwrap_or_default();
    let header = if kind == BlockKind::Log {
        LogBlockHeader {
            magic: LOG_BLOCK_MAGIC,
            stream_id: stream,
            block_seq: state.next_log_block_seq,
            next_block: NO_NEXT_BLOCK,
            entry_count: 0,
        }
        .as_bytes()
        .to_vec()
    } else {
        DataChunkHeader {
            magic: DATA_CHUNK_MAGIC,
            stream_id: stream,
            chunk_seq: state.next_data_chunk_seq,
            next_chunk: NO_NEXT_BLOCK,
            chunk_blocks: count as u32,
            tail_block_delta: 0,
            tail_in_block: size_of::<DataChunkHeader>() as u32,
        }
        .as_bytes()
        .to_vec()
    };
    bytes[at * BLOCK_SIZE..at * BLOCK_SIZE + header.len()].copy_from_slice(&header);
}

#[test]
fn allocation_staged_free_bodies_all_21_combinations_resume() -> Result<()> {
    let mut combinations = 0;
    let mut images = 0;
    let mut failures = Vec::new();
    for count in [1usize, 3] {
        for new_kind in [BlockKind::Log, BlockKind::ObjectData, BlockKind::LinearUndo] {
            if count == 3 && new_kind == BlockKind::Log {
                continue;
            }
            for old_kind in [BlockKind::Log, BlockKind::ObjectData, BlockKind::LinearUndo] {
                if count == 3 && old_kind == BlockKind::Log {
                    continue;
                }
                for old_base in [7, 8] {
                    if old_kind == new_kind && old_base == 7 {
                        continue;
                    }
                    combinations += 1;
                    let seed = ImageSeed::new(count)?;
                    let new = BlockMeta::active(
                        new_kind,
                        3,
                        owner(new_kind, 7),
                        seed.start as u32,
                        count as u32,
                    );
                    let retired = BlockMeta {
                        state: BlockState::Retired as u8,
                        ..BlockMeta::active(
                            old_kind,
                            2,
                            owner(old_kind, old_base),
                            seed.start as u32,
                            count as u32,
                        )
                    };
                    for mask in 0usize..1 << count {
                        images += 1;
                        let name = format!(
                            "count{count}-old{old_kind:?}-{old_base}-new{new_kind:?}-mask{mask:03b}"
                        );
                        let mut bytes = seed.bytes.clone();
                        // Header durability is a writer premise established
                        // before any independently persisted new Active cell.
                        empty_header(&seed, &mut bytes, seed.start, count, new_kind);
                        for span in 0..count {
                            seed.metadata(
                                &mut bytes,
                                span,
                                if mask & (1 << span) != 0 {
                                    new
                                } else {
                                    BlockMeta {
                                        state: BlockState::Free as u8,
                                        kind: BlockKind::Free as u8,
                                        generation: new.generation,
                                        ..retired
                                    }
                                },
                            )?;
                        }
                        let path = seed.persist(&name, &bytes)?;
                        for restart in 0..2 {
                            let result = (|| -> Result<()> {
                                let image = FileBackedMemoryBlockRegion::open_for_test(&path)?;
                                for span in seed.start..seed.start + count {
                                    ensure!(
                                        image.current_block_meta(span as u32)?
                                            == if mask == 0 {
                                                free_at_generation(new.generation)
                                            } else {
                                                new
                                            },
                                        "wrong completed owner/kind/generation or head/count"
                                    );
                                }
                                let reader = GcPageReader::from_region_view(&image.view())?;
                                ensure!(
                                    ValidatedControlBundle::read_selected(&reader, 0)?
                                        .context("retained seal disappeared")?
                                        .id()
                                        == seed.selected,
                                    "activation repair changed retained authority"
                                );
                                Ok(())
                            })();
                            if let Err(error) = result {
                                failures.push(format!("{name}, restart {restart}: {error:#}"));
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(combinations, 21);
    assert_eq!(images, 78);
    assert!(
        failures.is_empty(),
        "legal cross-identity images failed: {failures:#?}"
    );
    Ok(())
}

#[test]
fn allocation_cross_identity_conflicts_reject_before_any_earlier_repair_io() -> Result<()> {
    for conflict in ["old-owners", "old-kinds", "old-log-three", "free-kind"] {
        let seed = ImageSeed::new(8)?;
        let mut bytes = seed.bytes.clone();
        let first = BlockMeta::active(
            BlockKind::ObjectData,
            0,
            owner(BlockKind::ObjectData, 7),
            seed.start as u32,
            3,
        );
        empty_header(&seed, &mut bytes, seed.start, 3, BlockKind::ObjectData);
        seed.metadata(&mut bytes, 0, first)?;
        // The earlier extent is independently repairable, but a later global
        // conflict must prevent even its first repair write/flush/fence.
        let later = seed.start + 5;
        let new = BlockMeta::active(
            BlockKind::ObjectData,
            3,
            owner(BlockKind::ObjectData, 7),
            later as u32,
            3,
        );
        let retired = BlockMeta {
            state: BlockState::Retired as u8,
            ..BlockMeta::active(
                BlockKind::LinearUndo,
                2,
                owner(BlockKind::LinearUndo, 8),
                later as u32,
                3,
            )
        };
        let free = BlockMeta {
            generation: 3,
            ..BlockMeta::free()
        };
        empty_header(&seed, &mut bytes, later, 3, BlockKind::ObjectData);
        seed.metadata(&mut bytes, 5, new)?;
        let (middle, last) = match conflict {
            "old-owners" => (
                retired,
                BlockMeta {
                    owner_thread: owner(BlockKind::LinearUndo, 9),
                    ..retired
                },
            ),
            "old-kinds" => (
                retired,
                BlockMeta {
                    kind: BlockKind::ObjectData as u8,
                    owner_thread: owner(BlockKind::ObjectData, 8),
                    ..retired
                },
            ),
            "old-log-three" => {
                let bad = BlockMeta {
                    kind: BlockKind::Log as u8,
                    owner_thread: 8,
                    ..retired
                };
                (bad, bad)
            }
            "free-kind" => (
                free,
                BlockMeta {
                    kind: BlockKind::ObjectData as u8,
                    ..free
                },
            ),
            _ => unreachable!(),
        };
        seed.metadata(&mut bytes, 6, middle)?;
        seed.metadata(&mut bytes, 7, last)?;
        let path = seed.persist(conflict, &bytes)?;
        {
            let _measure = io_measurement::begin();
            assert!(
                FileBackedMemoryBlockRegion::open_for_test(&path).is_err(),
                "accepted {conflict}"
            );
            let io = io_measurement::snapshot();
            assert_eq!(io.write_attempted_calls, 0, "{conflict}");
            assert_eq!(io.flush_attempted_calls, 0, "{conflict}");
            assert_eq!(io.fence_data_attempted_calls, 0, "{conflict}");
            assert_eq!(io.fence_all_attempted_calls, 0, "{conflict}");
        }
        assert_eq!(
            std::fs::read(&path)?,
            bytes,
            "mutated rejected {conflict} image"
        );
    }
    Ok(())
}
