use super::*;
use crate::runtime::transaction::persist::DirectorySourceRef;
use alloc::collections::BTreeMap;

#[derive(Default)]
struct MemoryStore {
    pages: BTreeMap<GcPageRef, Vec<u8>>,
    reads: usize,
    next: u32,
    generation: u32,
    appended: u64,
    lose_ack: bool,
}

impl GcPageStore for MemoryStore {
    fn read_page(&mut self, reference: GcPageRef) -> Result<Vec<u8>> {
        self.reads += 1;
        self.pages
            .get(&reference)
            .cloned()
            .context("missing addressed page")
    }
    fn append_page(&mut self, bytes: &[u8]) -> Result<GcPageRef> {
        self.next += 1;
        let reference = GcPageRef {
            incarnation_high: 1,
            incarnation_low: 2,
            region: 0,
            chunk: self.next,
            block: self.next,
            generation: self.generation,
            offset: 0,
            len: bytes.len() as u32 + FRAME as u32,
            stream: STREAM,
            txid: 1,
            epoch: 1,
            sequence: 1,
            checksum: crc32fast::hash(bytes),
            kind: 0,
        };
        self.pages.insert(reference, bytes.to_vec());
        self.appended += reference.len as u64;
        ensure!(!self.lose_ack, "injected append acknowledgement loss");
        Ok(reference)
    }
    fn publish(&mut self, _: &[u8]) -> Result<GcPageRef> {
        bail!("radix builder must never publish")
    }
}

fn entry(id: u64) -> DirectoryEntry {
    DirectoryEntry {
        directory_version: 42,
        source: DirectorySourceRef {
            incarnation_high: 1,
            incarnation_low: 2,
            region: 0,
            chunk: 8,
            block: 9,
            generation: 7,
            offset: 28,
            record_len: 65_537,
            object: id,
            version: 11,
            layout: 1,
            kind: if id & 1 == 0 { 6 } else { 7 },
        },
    }
}

fn build(
    store: &mut MemoryStore,
    previous: Option<DirectoryRoot>,
    entries: impl IntoIterator<Item = DirectoryEntry>,
) -> (DirectoryRoot, u64, u64) {
    let mut builder = RadixBuilder::new(previous);
    assert!(builder.release_buffers().is_err());
    let start = store.appended;
    for e in entries {
        let before = store.appended;
        builder.push(store, e).unwrap();
        assert!(store.appended - before < 64 * 1024);
        assert!(builder.buffered_bytes() <= 128 * 1024);
    }
    let before = store.appended;
    let root = builder.finish(store).unwrap();
    assert!(store.appended - before < 64 * 1024);
    assert_eq!(builder.finish(store).unwrap(), root);
    assert_eq!(store.appended - start, builder.bytes_written());
    assert!(builder.buffered_bytes() <= 128 * 1024);
    let written = builder.bytes_written();
    let reused = builder.reused_pages();
    builder.release_buffers().unwrap();
    assert_eq!(builder.buffered_bytes(), 0);
    assert_eq!(builder.finish(store).unwrap(), root);
    assert!(builder.push(store, entry(999)).is_err());
    validate(store, root).unwrap();
    // Closure coverage belongs to a complete ordinal traversal, not the
    // bounded root check that production repeats on every cursor step.
    let mut previous = None;
    for ordinal in 0..root.count {
        let id = entry_at(store, root, ordinal)
            .unwrap()
            .unwrap()
            .source
            .object;
        assert!(previous.is_none_or(|last| last < id));
        previous = Some(id);
    }
    (root, written, reused)
}

fn repair_crc(bytes: &mut [u8]) {
    let end = bytes.len() - CRC;
    let crc = crc32fast::hash(&bytes[..end]);
    bytes[end..].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn unchanged_reuses_exact_root_and_zero_appends_including_empty() {
    let mut store = MemoryStore::default();
    let ids = [0, 1, 15, 16, 255, 256, (1u64 << 59) + 17, (1u64 << 60) - 1];
    let (root, _, _) = build(&mut store, None, ids.map(entry));
    let pages = store.pages.len();
    let (same, written, reused) = build(&mut store, Some(root), ids.map(entry));
    assert_eq!(same, root);
    assert_eq!(written, 0);
    assert_eq!(reused as usize, pages);
    assert_eq!(store.pages.len(), pages);
    let (empty, written, _) = build(&mut store, Some(root), []);
    assert_eq!(empty.count, 0);
    assert_eq!(written, (HEADER + CRC + FRAME) as u64);
    assert!(get_raw(&mut store, empty, 0).unwrap().is_none());
    assert!(entry_at(&mut store, empty, 0).unwrap().is_none());
    assert!(next_raw(&mut store, empty, None).unwrap().is_none());
    let (same, written, reused) = build(&mut store, Some(empty), []);
    assert_eq!(same, empty);
    assert_eq!(written, 0);
    assert_eq!(reused, 1);
    assert!(contains_page_ref(&mut store, empty, empty.root).unwrap());
}

#[test]
fn sparse_insert_delete_prunes_and_preserves_unrelated_subtrees() {
    let mut store = MemoryStore::default();
    let high = (1u64 << 59) + 19;
    let (a, _, _) = build(&mut store, None, [0, 16, high].map(entry));
    let high_leaf = find(&mut store, a, 0, high >> 4)
        .unwrap()
        .unwrap()
        .0
        .reference;
    let removed_leaf = find(&mut store, a, 0, 1).unwrap().unwrap().0.reference;
    let (b, _, reused) = build(&mut store, Some(a), [0, 15, 256, high].map(entry));
    assert!(reused > 0);
    assert_eq!(b.count, 4);
    assert_eq!(
        find(&mut store, b, 0, high >> 4)
            .unwrap()
            .unwrap()
            .0
            .reference,
        high_leaf
    );
    assert!(find(&mut store, b, 0, 1).unwrap().is_none());
    assert!(!contains_page_ref(&mut store, b, removed_leaf).unwrap());
    assert!(get_raw(&mut store, b, 16).unwrap().is_none());
    for (ordinal, id) in [0, 15, 256, high].into_iter().enumerate() {
        store.reads = 0;
        assert_eq!(
            entry_at(&mut store, b, ordinal as u64).unwrap(),
            Some(entry(id))
        );
        assert_eq!(store.reads, 16);
        store.reads = 0;
        assert_eq!(get_raw(&mut store, b, id).unwrap(), Some(entry(id)));
        assert_eq!(store.reads, 16);
    }
    assert!(entry_at(&mut store, b, 4).unwrap().is_none());
    assert_eq!(next_raw(&mut store, b, None).unwrap(), Some(entry(0)));
    assert_eq!(next_raw(&mut store, b, Some(0)).unwrap(), Some(entry(15)));
    assert_eq!(next_raw(&mut store, b, Some(15)).unwrap(), Some(entry(256)));
    assert_eq!(
        next_raw(&mut store, b, Some(256)).unwrap(),
        Some(entry(high))
    );
    assert!(next_raw(&mut store, b, Some(high)).unwrap().is_none());
    assert!(next_raw(&mut store, b, Some(u64::MAX)).unwrap().is_none());
    // The test store contains metadata only: none of these operations can
    // validate or dereference the deliberately unavailable object records.
}

#[test]
fn one_leaf_mutation_writes_sixteen_nodes_independent_of_heap_size() {
    for (count, expected_written) in [(1, 2728), (64, 4312), (2048, 5984)] {
        let mut store = MemoryStore::default();
        let (old, _, _) = build(&mut store, None, (0..count).map(|i| entry(i * 16)));
        let before = store.pages.len();
        let entries = (0..count).map(|i| {
            let mut e = entry(i * 16);
            if i == count / 2 {
                e.directory_version += 1;
            }
            e
        });
        let (_, written, _) = build(&mut store, Some(old), entries);
        assert_eq!(store.pages.len() - before, 16);
        assert_eq!(written, expected_written);
    }
}

#[test]
fn shared_generations_and_orphan_addresses_are_distinct() {
    let mut store = MemoryStore::default();
    let ids = [0, 256, 1u64 << 59];
    let (a, _, _) = build(&mut store, None, ids.map(entry));
    let shared = find(&mut store, a, 0, 0).unwrap().unwrap().0.reference;
    store.generation = 2;
    let (b, _, _) = build(&mut store, Some(a), [0, 256, 257, 1u64 << 59].map(entry));
    store.generation = 3;
    let (c, _, _) = build(
        &mut store,
        Some(b),
        [0, 256, 257, 1u64 << 59, (1u64 << 59) + 1].map(entry),
    );
    assert!(contains_page_ref(&mut store, c, shared).unwrap());
    // Same semantic contents, epoch, and sequence, but a different append
    // attempt. Neither the orphan root nor its duplicate leaf is a dependency.
    let (orphan, _, _) = build(
        &mut store,
        None,
        [0, 256, 257, 1u64 << 59, (1u64 << 59) + 1].map(entry),
    );
    let duplicate = find(&mut store, orphan, 0, 0).unwrap().unwrap().0.reference;
    assert!(!contains_page_ref(&mut store, c, orphan.root).unwrap());
    assert!(!contains_page_ref(&mut store, c, duplicate).unwrap());
    // Simulate retirement of every known page not reachable from c, including
    // abandoned attempts. Shared pages must remain usable afterwards.
    for candidate in store.pages.keys().copied().collect::<Vec<_>>() {
        if !contains_page_ref(&mut store, c, candidate).unwrap() {
            store.pages.remove(&candidate);
        }
    }
    validate(&mut store, c).unwrap();
    assert_eq!(get_raw(&mut store, c, 0).unwrap(), Some(entry(0)));
}

#[test]
fn missing_corrupt_and_count_mismatch_fail_closed_even_for_negative_reads() {
    let mut store = MemoryStore::default();
    let (root, _, _) = build(&mut store, None, [0, 16].map(entry));
    let leaf = find(&mut store, root, 0, 0).unwrap().unwrap().0.reference;
    let good = store.pages.remove(&leaf).unwrap();
    assert!(get_raw(&mut store, root, 1).is_err());
    assert!(entry_at(&mut store, root, 0).is_err());
    assert!(next_raw(&mut store, root, None).is_err());
    validate(&mut store, root).unwrap(); // the missing leaf is not a root dependency
    let mut builder = RadixBuilder::new(Some(root));
    builder.push(&mut store, entry(0)).unwrap();
    assert!(builder.finish(&mut store).is_err());
    let mut corrupt = good.clone();
    corrupt[HEADER] ^= 1;
    store.pages.insert(leaf, corrupt);
    assert!(get_raw(&mut store, root, 1).is_err());
    store.pages.insert(leaf, good);
    let wrong = DirectoryRoot { count: 0, ..root };
    assert!(get_raw(&mut store, wrong, 99).is_err());
    assert!(entry_at(&mut store, wrong, u64::MAX).is_err());
    assert!(next_raw(&mut store, wrong, Some(u64::MAX)).is_err());
}

#[test]
fn oversized_root_and_child_are_rejected_before_addressed_io() {
    let mut store = MemoryStore::default();
    let (root, _, _) = build(&mut store, None, [entry(0)]);
    let mut too_big = root;
    too_big.root.len = 60_000;
    store.reads = 0;
    assert!(get_raw(&mut store, too_big, 0).is_err());
    assert_eq!(store.reads, 0);
    let original = store.pages[&root.root].clone();
    let mut bytes = original.clone();
    bytes[HEADER + 36..HEADER + 40].copy_from_slice(&60_000u32.to_le_bytes());
    repair_crc(&mut bytes);
    store.pages.insert(root.root, bytes);
    store.reads = 0;
    assert!(get_raw(&mut store, root, 0).is_err());
    assert_eq!(store.reads, 1);
    store.pages.insert(root.root, original);
    let huge_candidate = GcPageRef {
        len: 60_000,
        ..root.root
    };
    store.reads = 0;
    assert!(contains_page_ref(&mut store, root, huge_candidate).unwrap());
    assert_eq!(store.reads, 1); // current root only; candidate never read
}

#[test]
fn canonical_padding_links_prefixes_levels_and_storage_identity() {
    let mut store = MemoryStore::default();
    let (root, _, _) = build(&mut store, None, [entry(0)]);
    let good = store.pages[&root.root].clone();
    // Recompute CRC so each independent structural safeguard is exercised.
    for at in [5, 26, 8, 24, HEADER + GcPageRef::ENCODED_LEN, HEADER + 72] {
        let mut bad = good.clone();
        bad[at] ^= 1;
        repair_crc(&mut bad);
        store.pages.insert(root.root, bad);
        assert!(
            validate(&mut store, root).is_err(),
            "accepted corruption at {at}"
        );
    }
    for (at, value) in [(4, 14), (HEADER + 40, 0), (HEADER, 9)] {
        let mut bad = good.clone();
        bad[at] = value;
        repair_crc(&mut bad);
        store.pages.insert(root.root, bad);
        assert!(get_raw(&mut store, root, 0).is_err());
    }
    // Generation is part of the addressed identity, not a parent equality
    // constraint: redirecting it must miss, while real shared generations work.
    let mut bad = good.clone();
    bad[HEADER + 28] ^= 1;
    repair_crc(&mut bad);
    store.pages.insert(root.root, bad);
    assert!(get_raw(&mut store, root, 0).is_err());
    store.pages.insert(root.root, good);
    let leaf = find(&mut store, root, 0, 0).unwrap().unwrap().0.reference;
    let leaf_good = store.pages[&leaf].clone();
    for at in [4, 8, 16, 24, HEADER + 127, HEADER + 8 + 48] {
        let mut bad = leaf_good.clone();
        bad[at] ^= 1;
        repair_crc(&mut bad);
        store.pages.insert(leaf, bad);
        assert!(get_raw(&mut store, root, 0).is_err());
    }
}

#[test]
fn membership_legacy_false_unknown_conservative_and_corrupt_required_error() {
    let mut store = MemoryStore::default();
    let (root, _, _) = build(&mut store, None, [entry(0)]);
    for magic in [b"RGL5", b"RGI5"] {
        let old = store.append_page(magic).unwrap();
        assert!(!contains_page_ref(&mut store, root, old).unwrap());
    }
    let unknown = store.append_page(b"future schema").unwrap();
    assert!(contains_page_ref(&mut store, root, unknown).unwrap());
    let leaf = find(&mut store, root, 0, 0).unwrap().unwrap().0.reference;
    store.pages.get_mut(&leaf).unwrap()[HEADER] ^= 1;
    assert!(contains_page_ref(&mut store, root, leaf).is_err());
}

#[test]
fn unsorted_invalid_and_lost_ack_poison_builder() {
    let mut store = MemoryStore::default();
    for bad in [entry(7), entry(6), entry(1u64 << 60)] {
        let mut builder = RadixBuilder::new(None);
        builder.push(&mut store, entry(7)).unwrap();
        assert!(builder.push(&mut store, bad).is_err());
        assert!(builder.finish(&mut store).is_err());
        assert!(builder.push(&mut store, entry(16)).is_err());
    }
    // Both a transition append and a finish append can lose acknowledgement.
    for fail_in_push in [false, true] {
        let mut builder = RadixBuilder::new(None);
        builder.push(&mut store, entry(0)).unwrap();
        let before = store.pages.len();
        store.lose_ack = true;
        if fail_in_push {
            assert!(builder.push(&mut store, entry(16)).is_err());
        } else {
            assert!(builder.finish(&mut store).is_err());
        }
        assert_eq!(store.pages.len(), before + 1);
        store.lose_ack = false;
        assert!(builder.finish(&mut store).is_err());
        assert!(builder.push(&mut store, entry(256)).is_err());
        assert!(builder.release_buffers().is_err());
        assert_eq!(store.pages.len(), before + 1);
    }
}

#[test]
fn burst_buffer_limits_and_deterministic_encoding_across_radix_boundaries() {
    let mut store = MemoryStore::default();
    let mut ids = Vec::new();
    for shift in 0..60 {
        ids.push((1u64 << shift) - 1);
        ids.push(1u64 << shift);
    }
    ids.push((1u64 << 60) - 1);
    ids.sort_unstable();
    ids.dedup();
    let (root, _, _) = build(&mut store, None, ids.iter().copied().map(entry));
    for (ordinal, &id) in ids.iter().enumerate() {
        assert_eq!(
            entry_at(&mut store, root, ordinal as u64).unwrap(),
            Some(entry(id))
        );
        assert_eq!(get_raw(&mut store, root, id).unwrap(), Some(entry(id)));
        assert_eq!(
            next_raw(&mut store, root, id.checked_sub(1)).unwrap(),
            Some(entry(id))
        );
    }
    let mut second = MemoryStore::default();
    let (same, _, _) = build(&mut second, None, ids.into_iter().map(entry));
    assert_eq!(same, root);
    assert_eq!(second.pages, store.pages);
}

#[test]
fn dense_leaves_and_repeated_mixed_updates_match_ordered_model() {
    let mut store = MemoryStore::default();
    let mut model = (0..513)
        .map(|id| (id, entry(id)))
        .collect::<BTreeMap<_, _>>();
    let mut previous = None;
    let mut random = 0x1234_5678_9abc_def0u64;
    for generation in 0..8 {
        store.generation = generation;
        for _ in 0..64 {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let id = if random & 1 == 0 {
                random % 700
            } else {
                (1u64 << 59) + (random % 700) * 16
            };
            match random % 3 {
                0 => {
                    model.remove(&id);
                }
                _ => {
                    let mut e = entry(id);
                    e.directory_version += u64::from(generation);
                    e.source.version += generation;
                    model.insert(id, e);
                }
            }
        }
        let (root, _, _) = build(&mut store, previous, model.values().copied());
        assert_eq!(root.count as usize, model.len());
        let mut after = None;
        for (ordinal, (&id, &expected)) in model.iter().enumerate() {
            assert_eq!(
                entry_at(&mut store, root, ordinal as u64).unwrap(),
                Some(expected)
            );
            assert_eq!(get_raw(&mut store, root, id).unwrap(), Some(expected));
            assert_eq!(next_raw(&mut store, root, after).unwrap(), Some(expected));
            after = Some(id);
        }
        assert!(next_raw(&mut store, root, after).unwrap().is_none());
        for id in 0..700 {
            assert_eq!(
                get_raw(&mut store, root, id).unwrap(),
                model.get(&id).copied()
            );
        }
        previous = Some(root);
    }
}

#[test]
fn validate_is_one_read_for_any_heap_and_missing_deep_pages_fail_on_traversal() {
    for count in [0, 1, 64, 2048] {
        let mut store = MemoryStore::default();
        let (root, _, _) = build(&mut store, None, (0..count).map(|id| entry(id * 16)));
        store.reads = 0;
        validate(&mut store, root).unwrap();
        assert_eq!(
            store.reads, 1,
            "root validation scaled with heap size {count}"
        );
        if count == 0 {
            continue;
        }

        // Remove only the last leaf. Root framing, counts, and immediate
        // addressed links remain valid; preceding ordinal steps still succeed.
        let last_leaf = find(&mut store, root, 0, count - 1)
            .unwrap()
            .unwrap()
            .0
            .reference;
        store.pages.remove(&last_leaf).unwrap();
        store.reads = 0;
        validate(&mut store, root).unwrap();
        assert_eq!(store.reads, 1);

        for ordinal in 0..count {
            // Model the cursor's repeated validation and one-ordinal step.
            store.reads = 0;
            validate(&mut store, root).unwrap();
            assert_eq!(store.reads, 1);
            let result = entry_at(&mut store, root, ordinal);
            assert_eq!(store.reads, 17);
            if ordinal == count - 1 {
                assert!(
                    result.is_err(),
                    "missing final leaf accepted as complete coverage"
                );
            } else {
                assert_eq!(result.unwrap(), Some(entry(ordinal * 16)));
            }
        }
    }
}

// Emit actual legacy DGI2 payloads, including all canonical empty link slots.
// Existing leaves are retained verbatim; this does not invoke the current
// builder to encode any legacy index page.
fn fixed_index_fixture(store: &mut MemoryStore, link: Link, level: u8, p: u64) -> Link {
    if level == 0 {
        return link;
    }
    let node = read(store, link, level, p).unwrap();
    let mut bytes = header(level, p, node.count, 0, INDEX_BYTES);
    bytes[..4].copy_from_slice(b"DGI2");
    for (s, child) in node.children.into_iter().enumerate() {
        if let Some(child) = child {
            let child = fixed_index_fixture(store, child, level - 1, (p << 4) | s as u64);
            bytes.extend_from_slice(&child.reference.encode());
            bytes.extend_from_slice(&child.count.to_le_bytes());
        } else {
            bytes.extend_from_slice(&[0; LINK_BYTES]);
        }
    }
    let crc = crc32fast::hash(&bytes);
    bytes.extend_from_slice(&crc.to_le_bytes());
    assert_eq!(bytes.len(), INDEX_BYTES);
    Link {
        reference: store.append_page(&bytes).unwrap(),
        count: node.count,
    }
}

#[test]
fn legacy_fixed_indexes_read_and_migrate_once_reusing_unchanged_leaves() {
    let mut store = MemoryStore::default();
    let (original, _, _) = build(&mut store, None, (0..32).map(entry));
    let old = fixed_index_fixture(&mut store, root_link(original), LEVELS, 0);
    let old = DirectoryRoot {
        root: old.reference,
        count: old.count,
    };
    assert!(store.pages[&old.root].starts_with(b"DGI2"));
    assert_eq!(old.root.len as usize, INDEX_BYTES + FRAME);
    for ordinal in 0..32 {
        assert_eq!(
            entry_at(&mut store, old, ordinal).unwrap(),
            Some(entry(ordinal))
        );
        assert_eq!(
            get_raw(&mut store, old, ordinal).unwrap(),
            Some(entry(ordinal))
        );
        assert_eq!(
            next_raw(&mut store, old, ordinal.checked_sub(1)).unwrap(),
            Some(entry(ordinal))
        );
    }
    let leaves = [0, 1].map(|p| find(&mut store, old, 0, p).unwrap().unwrap().0.reference);
    // The compatibility reader must still reject nonzero padding in an absent
    // fixed slot, even when the checksum is correct.
    let good = store.pages[&old.root].clone();
    let mut bad = good.clone();
    bad[HEADER + LINK_BYTES] = 1;
    repair_crc(&mut bad);
    store.pages.insert(old.root, bad);
    assert!(validate(&mut store, old).is_err());
    store.pages.insert(old.root, good);

    let before = store.next;
    let (new, written, reused) = build(&mut store, Some(old), (0..32).map(entry));
    assert_eq!(store.next - before, 15);
    assert_eq!(reused, 2);
    assert_eq!(written, 2608); // fifteen headers/frames, sixteen present links
    for (reference, bytes) in &store.pages {
        if reference.chunk > before {
            assert!(bytes.starts_with(b"DGI3"));
        }
    }
    for (p, leaf) in leaves.into_iter().enumerate() {
        assert_eq!(
            find(&mut store, new, 0, p as u64)
                .unwrap()
                .unwrap()
                .0
                .reference,
            leaf
        );
        assert!(contains_page_ref(&mut store, new, leaf).unwrap());
    }
    assert!(!contains_page_ref(&mut store, new, old.root).unwrap());
    let (same, written, _) = build(&mut store, Some(new), (0..32).map(entry));
    assert_eq!(same, new);
    assert_eq!(written, 0);

    let (empty, _, _) = build(&mut store, None, []);
    let old_empty = fixed_index_fixture(&mut store, root_link(empty), LEVELS, 0);
    let old_empty = DirectoryRoot {
        root: old_empty.reference,
        count: 0,
    };
    validate(&mut store, old_empty).unwrap();
    assert!(get_raw(&mut store, old_empty, 0).unwrap().is_none());
    let (new_empty, written, reused) = build(&mut store, Some(old_empty), []);
    assert_eq!(new_empty.count, 0);
    assert_eq!(written, 80);
    assert_eq!(reused, 0);
}

#[test]
fn dense_32_object_hot_update_fits_four_kib_payload_in_sixteen_nodes() {
    let mut store = MemoryStore::default();
    let (old, _, _) = build(&mut store, None, (0..32).map(entry));
    let before = store.next;
    let (root, written, _) = build(
        &mut store,
        Some(old),
        (0..32).map(|id| {
            let mut e = entry(id);
            if id == 7 {
                e.directory_version += 1;
            }
            e
        }),
    );
    assert_eq!(store.next - before, 16);
    assert_eq!(written, 4736);
    let payload: usize = store
        .pages
        .iter()
        .filter(|(r, _)| r.chunk > before)
        .map(|(_, bytes)| bytes.len())
        .sum();
    assert_eq!(payload, 4032);
    assert!(payload <= 4 * 1024);
    assert_eq!(root.count, 32);
}

#[test]
fn compact_index_bitmap_counts_and_truncation_fail_closed() {
    let mut store = MemoryStore::default();
    let (root, _, _) = build(&mut store, None, [entry(0)]);
    let good = store.pages[&root.root].clone();
    assert!(is_page(&good));
    assert!(good.starts_with(b"DGI3"));
    assert_eq!(good.len(), HEADER + LINK_BYTES + CRC);
    // Zero/multiple selected links cannot accompany a one-link payload.
    for bitmap in [0u16, 3, u16::MAX] {
        let mut bad = good.clone();
        bad[24..26].copy_from_slice(&bitmap.to_le_bytes());
        repair_crc(&mut bad);
        store.pages.insert(root.root, bad);
        assert!(validate(&mut store, root).is_err());
    }
    // A present child may never encode an empty link, with or without a ref.
    for clear_ref in [false, true] {
        let mut bad = good.clone();
        bad[HEADER + GcPageRef::ENCODED_LEN..HEADER + LINK_BYTES].fill(0);
        if clear_ref {
            bad[HEADER..HEADER + GcPageRef::ENCODED_LEN].fill(0);
        }
        repair_crc(&mut bad);
        store.pages.insert(root.root, bad);
        assert!(validate(&mut store, root).is_err());
    }
    // Same popcount, wrong logical slot: root-only validation is bounded,
    // while the first ordinal proves the child's prefix mismatch on descent.
    let mut bad = good.clone();
    bad[24..26].copy_from_slice(&2u16.to_le_bytes());
    repair_crc(&mut bad);
    store.pages.insert(root.root, bad);
    validate(&mut store, root).unwrap();
    assert!(entry_at(&mut store, root, 0).is_err());
    // Decoder checks exact payload length before slicing link bytes, even if
    // addressed framing has not yet been checked by a caller.
    let mut truncated = good.clone();
    truncated.remove(HEADER);
    repair_crc(&mut truncated);
    assert!(Node::decode(truncated).is_err());
    let mut extra = good.clone();
    extra.splice(HEADER..HEADER, [0; LINK_BYTES]);
    repair_crc(&mut extra);
    assert!(Node::decode(extra).is_err());
    store.pages.insert(root.root, good);

    let (empty, _, _) = build(&mut store, None, []);
    assert_eq!(empty.root.len as usize, HEADER + CRC + FRAME);
    let mut bad = store.pages[&empty.root].clone();
    bad[4] = LEVELS - 1; // empty non-root index must be pruned
    repair_crc(&mut bad);
    assert!(Node::decode(bad).is_err());
}

#[test]
fn compact_reference_lengths_are_checked_before_root_or_child_io() {
    let mut store = MemoryStore::default();
    let (root, _, _) = build(&mut store, None, [entry(0)]);
    let base = HEADER + CRC + FRAME;
    for len in [
        base - 1,
        base + 1,
        base + LINK_BYTES - 1,
        INDEX_BYTES + FRAME + LINK_BYTES,
    ] {
        let bad = DirectoryRoot {
            root: GcPageRef {
                len: len as u32,
                ..root.root
            },
            ..root
        };
        store.reads = 0;
        assert!(validate(&mut store, bad).is_err());
        assert_eq!(store.reads, 0);
    }
    let good = store.pages[&root.root].clone();
    for len in [base, base + 1, INDEX_BYTES + FRAME + LINK_BYTES] {
        let mut bad = good.clone();
        bad[HEADER + 36..HEADER + 40].copy_from_slice(&(len as u32).to_le_bytes());
        repair_crc(&mut bad);
        store.pages.insert(root.root, bad);
        store.reads = 0;
        assert!(get_raw(&mut store, root, 0).is_err());
        assert_eq!(store.reads, 1); // reject the child ref while decoding its parent
    }
}
