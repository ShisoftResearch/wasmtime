use super::*;

fn policy(blocks: usize) -> Policy {
    Policy {
        raw_bytes: blocks * BLOCK_SIZE,
        metadata_bytes: 32 * 1024 * 1024,
        work: 4096,
        admission_bytes: 32 * 1024 * 1024,
    }
}

fn allocate(arena: &mut Arena, bytes: &[u8]) -> (Allocation, ObjectRecordLocation) {
    let plan = arena.plan(bytes.len()).unwrap();
    arena.allocate(bytes, plan).unwrap()
}

fn offset(location: ObjectRecordLocation) -> usize {
    location.data_block as usize * BLOCK_SIZE + location.data_offset as usize
}

#[test]
fn volatile_arena_reuses_more_than_raw_cap_with_one_pinned_live_body() {
    let mut arena = Arena::new(policy(1)).unwrap();
    let (anchor, location) = allocate(&mut arena, &[7; 52]);
    let body = vec![13; 513];
    let mut previous = None;
    let mut old = None;
    for _ in 0..2048 {
        let (allocation, current) = allocate(&mut arena, &body);
        if let Some(previous) = previous {
            assert_eq!(offset(current), previous);
        }
        if let Some(stale) = old {
            let before = arena.usage();
            assert!(arena.release(stale).is_err());
            assert_eq!(arena.usage(), before);
        }
        assert_eq!(arena.read(offset(current), body.len()).unwrap(), body);
        assert_eq!(arena.read(offset(location), 52).unwrap(), vec![7; 52]);
        assert_eq!(arena.usage().backing_bytes, BLOCK_SIZE);
        arena.release(allocation).unwrap();
        previous = Some(offset(current));
        old = Some(allocation);
    }
    assert!(arena.usage().counters.payload_copied_bytes > BLOCK_SIZE as u64);
    assert!(arena.usage().counters.reused_line_bytes > BLOCK_SIZE as u64);
    assert_eq!(arena.usage().occupied_bytes, IMMIX_LINE_SIZE);
    arena.release(anchor).unwrap();
    assert_eq!(arena.usage().free_bytes, BLOCK_SIZE);
    assert_eq!(arena.usage().debt_bytes, 0);
}

#[test]
fn volatile_arena_alignment_split_cross_line_reads_and_slack_are_exact() {
    let mut arena = Arena::new(policy(1)).unwrap();
    let (first, a) = allocate(&mut arena, &[1; 52]);
    let (second, b) = allocate(&mut arena, &[2; 257]);
    assert_eq!(offset(a) % 8, 0);
    assert_eq!(offset(b) % IMMIX_LINE_SIZE, 0);
    assert_eq!(arena.read(offset(b) + 240, 17).unwrap(), vec![2; 17]);
    assert!(arena.line_mark_for_offset(offset(b) + 256).unwrap());
    assert_eq!(arena.usage().occupied_bytes, 256 + 512);
    assert_eq!(arena.usage().slack_bytes, (256 - 52) + (512 - 257));
    assert_eq!(
        arena.read(offset(b) + 257, 512 - 257).unwrap(),
        vec![0; 512 - 257]
    );
    arena.release(second).unwrap();
    assert!(!arena.line_mark_for_offset(offset(b)).unwrap());
    assert_eq!(arena.read(offset(a), 52).unwrap(), vec![1; 52]);
    arena.release(first).unwrap();
    assert_eq!(arena.usage().slack_bytes, 0);
    assert_eq!(
        arena.available,
        1 << (BLOCK_SIZE / IMMIX_LINE_SIZE).trailing_zeros()
    );
}

#[test]
fn volatile_arena_fragmentation_backpressures_without_growth_and_coalesces() {
    let mut arena = Arena::new(policy(1)).unwrap();
    let data = vec![1; BLOCK_SIZE / 4];
    let allocations: Vec<_> = (0..4).map(|_| allocate(&mut arena, &data).0).collect();
    arena.release(allocations[0]).unwrap();
    arena.release(allocations[2]).unwrap();
    let before = arena.usage();
    assert_eq!(before.free_bytes, BLOCK_SIZE / 2);
    assert!(arena.plan(BLOCK_SIZE / 2).is_err());
    assert_eq!(arena.usage(), before);
    arena.release(allocations[1]).unwrap();
    let (joined, location) = allocate(&mut arena, &vec![3; BLOCK_SIZE / 2]);
    assert_eq!(offset(location), 0);
    arena.release(joined).unwrap();
    arena.release(allocations[3]).unwrap();
    assert_eq!(arena.usage().free_bytes, BLOCK_SIZE);
    assert!(arena.usage().counters.coalesces > 0);
}

#[test]
fn volatile_arena_growth_never_moves_existing_body_chunks() {
    let mut arena = Arena::new(policy(8)).unwrap();
    let (_, anchor) = allocate(&mut arena, &[9; 52]);
    let address = arena.chunks[0].bytes.as_ptr();
    let before = arena.usage();
    let big = vec![5; 2 * BLOCK_SIZE + 1];
    let plan = arena.plan(big.len()).unwrap();
    let overlap = plan.transient_bytes();
    let candidate = plan.admission.unwrap().metadata_candidate;
    let (_, second) = arena.allocate(&big, plan).unwrap();
    assert_eq!(arena.chunks[0].bytes.as_ptr(), address);
    assert_eq!(arena.read(offset(anchor), 52).unwrap(), vec![9; 52]);
    assert_eq!(arena.read(offset(second), big.len()).unwrap(), big);
    let usage = arena.usage();
    assert_eq!(usage.backing_bytes, 8 * BLOCK_SIZE);
    assert_eq!(usage.metadata_bytes, arena.metadata_bytes());
    assert_eq!(
        usage.counters.metadata_overlap_peak_bytes,
        before.metadata_bytes + candidate
    );
    assert_eq!(usage.counters.admission_transient_peak_bytes, overlap);
}

#[test]
fn volatile_arena_policy_rejections_precede_mutation_and_rejected_free_stays_live() {
    let mut arena = Arena::new(policy(1)).unwrap();
    let (allocation, location) = allocate(&mut arena, &[8; 52]);
    let before = arena.usage();
    let work = arena.policy.work;
    arena.policy.work = 0;
    assert!(arena.plan(52).is_err());
    assert!(arena.release(allocation).is_err());
    assert_eq!(arena.usage(), before);
    assert!(arena.line_mark_for_offset(offset(location)).unwrap());
    assert_eq!(arena.read(offset(location), 52).unwrap(), vec![8; 52]);
    arena.policy.work = work;
    let bytes = arena.policy.admission_bytes;
    arena.policy.admission_bytes = 0;
    assert!(arena.plan(52).is_err());
    assert_eq!(arena.usage(), before);
    arena.policy.admission_bytes = bytes;
    arena.release(allocation).unwrap();
    let mut empty = Arena::new(policy(1)).unwrap();
    empty.policy.metadata_bytes = size_of::<Arena>();
    let before = empty.usage();
    assert!(empty.plan(52).is_err());
    assert_eq!(empty.usage(), before);
}

#[test]
fn volatile_arena_stale_plan_double_free_and_wrong_receipts_do_not_mutate() {
    let mut arena = Arena::new(policy(1)).unwrap();
    let stale_plan = arena.plan(52).unwrap();
    let (old, _) = allocate(&mut arena, &[4; 52]);
    let before = arena.usage();
    assert!(arena.allocate(&[4; 52], stale_plan).is_err());
    assert_eq!(arena.usage(), before);
    let mut wrong = old;
    wrong.len += 1;
    assert!(arena.release(wrong).is_err());
    assert_eq!(arena.usage(), before);
    arena.release(old).unwrap();
    assert!(arena.release(old).is_err());
    let (new, location) = allocate(&mut arena, &[6; 52]);
    let before = arena.usage();
    assert!(arena.release(old).is_err());
    assert_eq!(arena.usage(), before);
    assert_eq!(arena.read(offset(location), 52).unwrap(), vec![6; 52]);
    arena.release(new).unwrap();
}

#[test]
fn volatile_arena_history_and_byte_counters_include_actual_initialization() {
    let mut arena = Arena::new(policy(1)).unwrap();
    let plan = arena.plan(52).unwrap();
    let metadata = plan.admission.unwrap().metadata_candidate;
    let (old, _) = arena.allocate(&[1; 52], plan).unwrap();
    let first = arena.usage().counters;
    assert_eq!(first.admitted_zeroed_bytes, BLOCK_SIZE as u64);
    assert_eq!(first.allocation_zeroed_bytes, 256);
    assert_eq!(first.payload_copied_bytes, 52);
    assert_eq!(first.metadata_written_bytes, metadata as u64);
    assert_eq!(first.reused_line_bytes, 0);
    arena.release(old).unwrap();
    let (_, _) = allocate(&mut arena, &[2; 52]);
    let second = arena.usage().counters;
    assert_eq!(second.reused_line_bytes, 256);
    assert_eq!(second.allocation_zeroed_bytes, 512);
    assert_eq!(second.payload_copied_bytes, 104);
    assert_eq!(second.admitted_zeroed_bytes, first.admitted_zeroed_bytes);
    assert!(second.max_steps <= arena.policy.work);
    assert!(second.max_byte_work <= arena.policy.admission_bytes);
}

#[test]
fn volatile_arena_range_reads_are_not_restricted_by_active_admission_policy() {
    let mut arena = Arena::new(policy(1)).unwrap();
    let (_, location) = allocate(&mut arena, &[3; 4096]);
    arena.policy.admission_bytes = 1;
    arena.policy.work = 0;
    assert!(arena.plan(4096).is_err());
    assert_eq!(arena.read(offset(location), 4096).unwrap(), vec![3; 4096]);
    let mut full = Arena::new(policy(1)).unwrap();
    allocate(&mut full, &vec![4; BLOCK_SIZE]);
    assert!(full.read(BLOCK_SIZE, 0).unwrap().is_empty());
    assert!(full.read(BLOCK_SIZE + 1, 0).is_err());
}

#[test]
fn volatile_arena_foreign_plans_and_allocations_cannot_mutate_another_arena() {
    let mut first = Arena::new(policy(1)).unwrap();
    let mut second = Arena::new(policy(1)).unwrap();
    let plan = first.plan(52).unwrap();
    let before = second.usage();
    assert!(second.allocate(&[1; 52], plan).is_err());
    assert_eq!(second.usage(), before);
    let (foreign, _) = allocate(&mut first, &[1; 52]);
    let (_, location) = allocate(&mut second, &[2; 52]);
    let before = second.usage();
    assert!(second.release(foreign).is_err());
    assert_eq!(second.usage(), before);
    assert_eq!(second.read(offset(location), 52).unwrap(), vec![2; 52]);
}

#[test]
fn volatile_arena_mixed_split_coalesce_matches_nonoverlapping_line_model() {
    let mut arena = Arena::new(policy(1)).unwrap();
    let mut lines = vec![false; BLOCK_SIZE / IMMIX_LINE_SIZE];
    let mut live: Vec<(Allocation, ObjectRecordLocation, Vec<u8>)> = Vec::new();
    let sizes = [1, 52, 257, 900, 4096, 16385, 70000];
    let mut seed = 1u64;
    for step in 0..2000 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        if !live.is_empty() && (seed & 3 == 0 || live.len() >= 12) {
            let index = (seed % live.len() as u64) as usize;
            let (allocation, _, _) = live.swap_remove(index);
            arena.release(allocation).unwrap();
            let start = allocation.line as usize;
            for line in &mut lines[start..start + (1usize << allocation.order)] {
                assert!(*line);
                *line = false;
            }
            assert!(arena.release(allocation).is_err());
        } else {
            let len = sizes[(seed % sizes.len() as u64) as usize];
            let before = arena.usage();
            match arena.plan(len) {
                Ok(plan) => {
                    let bytes = vec![step as u8; len];
                    let (allocation, location) = arena.allocate(&bytes, plan).unwrap();
                    let start = allocation.line as usize;
                    for line in &mut lines[start..start + (1usize << allocation.order)] {
                        assert!(!*line);
                        *line = true;
                    }
                    live.push((allocation, location, bytes));
                }
                Err(_) => assert_eq!(arena.usage(), before),
            }
        }
        let usage = arena.usage();
        assert_eq!(
            usage.occupied_bytes,
            lines.iter().filter(|&&used| used).count() * IMMIX_LINE_SIZE
        );
        assert_eq!(
            usage.slack_bytes,
            usage.occupied_bytes - live.iter().map(|(_, _, bytes)| bytes.len()).sum::<usize>()
        );
        if step % 40 == 0 {
            for (_, location, bytes) in &live {
                assert_eq!(arena.read(offset(*location), bytes.len()).unwrap(), *bytes);
            }
        }
    }
    for (allocation, _, _) in live {
        arena.release(allocation).unwrap();
    }
    assert_eq!(arena.usage().free_bytes, BLOCK_SIZE);
    assert_eq!(arena.usage().occupied_bytes, 0);
}
