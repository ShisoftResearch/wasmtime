//! Immutable current-object directory, published only by a directory manifest.
//!
//! Entries contain addresses, not object bytes. In particular, reading an entry
//! must not validate its source: post-checkpoint relocation may already have
//! retired that source. Recovery resolves the protected tail first.
//!
//! Each checkpoint rebuilds the full sorted snapshot: memory is bounded, but
//! reads and persisted bytes grow with the live-object count. There is no
//! unchanged-page reuse or dirty-only persistence as in the PGC mark tree.

use super::context::{self, ContextBuilder, ContextTag};
use super::page_store::{GcPageRef, GcPageStore};
use crate::prelude::*;
use crate::runtime::transaction::persist::{DirectorySourceRef, GcPageReader};
use crate::runtime::transaction::region_runtime::PersistentWinnerDirectory;
use crate::runtime::transaction::{ObjectId, PersistentObjectDirectoryEntry};

pub(crate) const ENTRY_BYTES: usize = 128;
pub(crate) const MAX_BUILDER_BYTES: usize = context::MAX_BUILDER_BYTES;
pub(crate) const MAX_STEP_BYTES: usize = context::MAX_STEP_BYTES;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DirectoryEntry {
    pub(crate) directory_version: u64,
    pub(crate) source: DirectorySourceRef,
}

impl DirectoryEntry {
    pub(crate) fn encode(self) -> Result<[u8; ENTRY_BYTES]> {
        self.source.validate()?;
        let mut bytes = [0; ENTRY_BYTES];
        bytes[..8].copy_from_slice(&self.directory_version.to_le_bytes());
        bytes[8..88].copy_from_slice(&self.source.encode());
        Ok(bytes)
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == ENTRY_BYTES && bytes[88..].iter().all(|b| *b == 0),
            "invalid directory entry framing"
        );
        Ok(Self {
            directory_version: u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            source: DirectorySourceRef::decode(&bytes[8..88])?,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DirectoryRoot {
    pub(crate) root: GcPageRef,
    pub(crate) count: u64,
}

/// Production immutable runtime base. Construction is only valid for the FINAL
/// checkpoint (or fully replayed equivalent) whose source spans were validated
/// before publication. The caller retains its physical dependencies. This must
/// never be used on a raw recovery base before resolving post-cut relocations.
#[derive(Debug)]
pub(crate) struct SnapshotDirectory {
    root: DirectoryRoot,
    reader: GcPageReader,
}

impl SnapshotDirectory {
    pub(crate) fn from_validated_checkpoint(
        root: DirectoryRoot,
        mut reader: GcPageReader,
    ) -> Result<Self> {
        root.validate(&mut reader)?;
        Ok(Self { root, reader })
    }

    fn materialize(&self, entry: DirectoryEntry) -> Result<PersistentObjectDirectoryEntry> {
        Ok(PersistentObjectDirectoryEntry {
            object_id: ObjectId {
                object_index: entry.source.object,
            },
            kind: match entry.source.kind {
                6 => crate::runtime::transaction::ObjectKind::Struct,
                7 => crate::runtime::transaction::ObjectKind::Array,
                _ => bail!("directory source has invalid packed object domain"),
            },
            directory_version: entry.directory_version,
            record_version: entry.source.version,
            type_layout_id: entry.source.layout,
            runtime_type_index: None,
            record_source: Some(
                self.reader
                    .resolve_authoritative_directory_source(entry.source)?,
            ),
        })
    }
}

impl PersistentWinnerDirectory for SnapshotDirectory {
    fn get_metadata(
        &self,
        object: ObjectId,
    ) -> Result<Option<crate::runtime::transaction::PersistentObjectMetadata>> {
        self.root
            .get_raw(&mut self.reader.clone(), object.object_index)?
            .map(|entry| {
                crate::runtime::transaction::PersistentObjectMetadata::from_source(
                    entry.directory_version,
                    entry.source,
                )
            })
            .transpose()
    }
    fn next_metadata_after(
        &self,
        after: Option<ObjectId>,
    ) -> Result<Option<crate::runtime::transaction::PersistentObjectMetadata>> {
        self.root
            .next_raw(&mut self.reader.clone(), after.map(|id| id.object_index))?
            .map(|entry| {
                crate::runtime::transaction::PersistentObjectMetadata::from_source(
                    entry.directory_version,
                    entry.source,
                )
            })
            .transpose()
    }
    fn next_id_after(&self, after: Option<ObjectId>) -> Result<Option<ObjectId>> {
        Ok(self
            .root
            .next_raw(&mut self.reader.clone(), after.map(|id| id.object_index))?
            .map(|entry| ObjectId {
                object_index: entry.source.object,
            }))
    }
    fn get(&self, object: ObjectId) -> Result<Option<PersistentObjectDirectoryEntry>> {
        self.root
            .get_raw(&mut self.reader.clone(), object.object_index)?
            .map(|entry| self.materialize(entry))
            .transpose()
    }
    fn next_after(
        &self,
        after: Option<ObjectId>,
    ) -> Result<Option<PersistentObjectDirectoryEntry>> {
        self.root
            .next_raw(&mut self.reader.clone(), after.map(|id| id.object_index))?
            .map(|entry| self.materialize(entry))
            .transpose()
    }
}

impl DirectoryRoot {
    /// Checks the declared byte coverage, including the explicit empty tree.
    /// Integrity failures are errors, never evidence that an object is absent.
    pub(crate) fn validate(self, store: &mut impl GcPageStore) -> Result<()> {
        let bytes = self
            .count
            .checked_mul(ENTRY_BYTES as u64)
            .context("directory length overflow")?;
        ensure!(
            context::tagged_blob_len(store, self.root, ContextTag::Directory)? == bytes,
            "directory count does not match tree coverage"
        );
        Ok(())
    }

    /// At most one bounded tree descent after checking root coverage. Entries
    /// divide a leaf exactly, so no entry requires two leaf buffers.
    pub(crate) fn entry_at(
        self,
        store: &mut impl GcPageStore,
        ordinal: u64,
    ) -> Result<Option<DirectoryEntry>> {
        self.validate(store)?;
        if ordinal >= self.count {
            return Ok(None);
        }
        let offset = ordinal
            .checked_mul(ENTRY_BYTES as u64)
            .context("directory ordinal overflow")?;
        let (leaf, at) =
            context::read_tagged_blob_leaf(store, self.root, ContextTag::Directory, offset)?;
        let end = at
            .checked_add(ENTRY_BYTES)
            .context("directory leaf offset overflow")?;
        Ok(Some(DirectoryEntry::decode(
            leaf.get(at..end).context("truncated directory entry")?,
        )?))
    }

    // The builder, or a complete recovery cursor, must have established strict
    // global ID order before a negative lookup grants retirement authority.
    // Root validation alone checks framing/coverage, not the entire closure.
    fn lower_bound(
        self,
        store: &mut impl GcPageStore,
        key: u64,
        strict: bool,
    ) -> Result<Option<DirectoryEntry>> {
        self.validate(store)?;
        let (mut lo, mut hi) = (0, self.count);
        // At most 57 ordinal probes because count*128 must fit u64. Including
        // the final ordinal and root checks, <=639 addressed reads per lookup.
        // One logical lookup is NOT a one-page slice-work unit.
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let entry = self
                .entry_at(store, mid)?
                .context("missing directory ordinal")?;
            if entry.source.object < key || (strict && entry.source.object == key) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        self.entry_at(store, lo)
    }

    pub(crate) fn get_raw(
        self,
        store: &mut impl GcPageStore,
        object: u64,
    ) -> Result<Option<DirectoryEntry>> {
        Ok(self
            .lower_bound(store, object, false)?
            .filter(|entry| entry.source.object == object))
    }

    pub(crate) fn next_raw(
        self,
        store: &mut impl GcPageStore,
        after: Option<u64>,
    ) -> Result<Option<DirectoryEntry>> {
        match after {
            None => self.entry_at(store, 0),
            Some(key) => self.lower_bound(store, key, true),
        }
    }

    pub(crate) fn contains_source(
        self,
        store: &mut impl GcPageStore,
        candidate: DirectorySourceRef,
    ) -> Result<bool> {
        candidate.validate()?;
        Ok(self
            .get_raw(store, candidate.object)?
            .is_some_and(|entry| entry.source == candidate))
    }

    pub(crate) fn contains_page_ref(
        self,
        store: &mut impl GcPageStore,
        candidate: GcPageRef,
    ) -> Result<bool> {
        self.validate(store)?;
        context::contains_tagged_page_ref(store, self.root, ContextTag::Directory, candidate)
    }
}

/// One fixed leaf and a bounded ancestor stack; no directory-sized map/vector.
/// Any failed append poisons the builder. Staged pages never grant authority.
pub(crate) struct DirectoryBuilder {
    tree: ContextBuilder,
    last: Option<u64>,
    count: u64,
    finished: Option<DirectoryRoot>,
    poisoned: bool,
}

impl DirectoryBuilder {
    pub(crate) fn new() -> Self {
        Self {
            tree: ContextBuilder::new(ContextTag::Directory),
            last: None,
            count: 0,
            finished: None,
            poisoned: false,
        }
    }
    pub(crate) fn push(
        &mut self,
        store: &mut impl GcPageStore,
        entry: DirectoryEntry,
    ) -> Result<()> {
        ensure!(
            !self.poisoned && self.finished.is_none(),
            "directory builder is sealed or poisoned"
        );
        let result = (|| {
            ensure!(
                self.last.is_none_or(|id| id < entry.source.object),
                "directory entries must have strictly increasing unique IDs"
            );
            let count = self
                .count
                .checked_add(1)
                .context("directory count overflow")?;
            count
                .checked_mul(ENTRY_BYTES as u64)
                .context("directory length overflow")?;
            self.tree.write(store, &entry.encode()?)?;
            self.count = count;
            self.last = Some(entry.source.object);
            Ok(())
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    pub(crate) fn finish(&mut self, store: &mut impl GcPageStore) -> Result<DirectoryRoot> {
        ensure!(!self.poisoned, "directory builder is poisoned");
        if let Some(root) = self.finished {
            return Ok(root);
        }
        match self.tree.finish(store) {
            Ok(root) => {
                let root = DirectoryRoot {
                    root,
                    count: self.count,
                };
                self.finished = Some(root);
                Ok(root)
            }
            Err(e) => {
                self.poisoned = true;
                Err(e)
            }
        }
    }
    pub(crate) fn release_buffers(&mut self) -> Result<()> {
        self.tree.release_buffers()
    }
    pub(crate) fn buffered_bytes(&self) -> usize {
        self.tree.buffered_bytes()
    }
    pub(crate) fn bytes_written(&self) -> u64 {
        self.tree.bytes_written
    }
}

#[derive(Debug, Default)]
pub(crate) struct DirectoryCursor {
    root: Option<DirectoryRoot>,
    ordinal: u64,
    previous: Option<u64>,
}
impl DirectoryCursor {
    /// The callback is consumed only on success. Retrying after callback failure
    /// repeats that entry; callers must make side effects idempotent.
    pub(crate) fn step(
        &mut self,
        store: &mut impl GcPageStore,
        root: DirectoryRoot,
        budget: usize,
        emit: &mut dyn FnMut(DirectoryEntry) -> Result<()>,
    ) -> Result<bool> {
        ensure!(budget > 0, "directory cursor requires a positive budget");
        root.validate(store)?;
        if let Some(expected) = self.root {
            ensure!(root == expected, "directory cursor changed immutable root");
        } else {
            self.root = Some(root);
        }
        ensure!(self.ordinal <= root.count, "directory cursor beyond tree");
        for _ in 0..budget {
            let Some(entry) = root.entry_at(store, self.ordinal)? else {
                return Ok(true);
            };
            ensure!(
                self.previous.is_none_or(|id| id < entry.source.object),
                "unordered directory entries"
            );
            emit(entry)?;
            self.previous = Some(entry.source.object);
            self.ordinal += 1;
        }
        Ok(self.ordinal == root.count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::vm::PackedGranuleDomain;
    use alloc::collections::BTreeMap;

    #[derive(Default)]
    struct Store {
        pages: BTreeMap<GcPageRef, Vec<u8>>,
        reads: usize,
        next: u32,
        fail_append: bool,
    }
    impl GcPageStore for Store {
        fn read_page(&mut self, reference: GcPageRef) -> Result<Vec<u8>> {
            self.reads += 1;
            self.pages
                .get(&reference)
                .cloned()
                .context("missing test directory page")
        }
        fn append_page(&mut self, bytes: &[u8]) -> Result<GcPageRef> {
            self.next += 1;
            let reference = GcPageRef {
                incarnation_high: 1,
                incarnation_low: 2,
                region: 0,
                chunk: self.next,
                block: self.next,
                generation: 1,
                offset: 0,
                len: bytes.len() as u32 + 44,
                stream: 0x1fff_fffa,
                txid: 1,
                epoch: 1,
                sequence: 1,
                checksum: 0,
                kind: 0,
            };
            self.pages.insert(reference, bytes.to_vec());
            // Exercise an uncertain append, not just an error before writing.
            ensure!(!self.fail_append, "injected append acknowledgement loss");
            Ok(reference)
        }
        fn publish(&mut self, _: &[u8]) -> Result<GcPageRef> {
            bail!("directory builder cannot publish")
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
                kind: PackedGranuleDomain::TStruct as u16,
            },
        }
    }
    fn build(store: &mut Store, ids: impl IntoIterator<Item = u64>) -> DirectoryRoot {
        let mut builder = DirectoryBuilder::new();
        for id in ids {
            builder.push(store, entry(id)).unwrap();
        }
        assert!(builder.buffered_bytes() <= MAX_BUILDER_BYTES);
        let root = builder.finish(store).unwrap();
        assert_eq!(builder.finish(store).unwrap(), root);
        builder.release_buffers().unwrap();
        assert_eq!(builder.buffered_bytes(), 0);
        root
    }

    #[test]
    fn directory_snapshot_rejects_removed_radix_formats_instead_of_empty_fallback() {
        // Exact empty-root framing used by the rejected experimental writers.
        // Retain only this rejection fixture, not their implementation/parser.
        for (magic, size) in [(b"DGI2", 1444usize), (b"DGI3", 36usize)] {
            let mut store = Store::default();
            let mut bytes = vec![0u8; size];
            bytes[..4].copy_from_slice(magic);
            bytes[4] = 15;
            let crc = crc32fast::hash(&bytes[..size - 4]);
            bytes[size - 4..].copy_from_slice(&crc.to_le_bytes());
            let root = DirectoryRoot {
                root: store.append_page(&bytes).unwrap(),
                count: 0,
            };
            assert!(root.validate(&mut store).is_err());
            assert!(root.get_raw(&mut store, 42).is_err());
            assert!(root.entry_at(&mut store, 0).is_err());
        }
    }

    #[test]
    fn directory_snapshot_encoding_sparse_giant_and_raw_lookup() {
        let original = entry((1u64 << 55) + 17);
        assert_eq!(
            DirectoryEntry::decode(&original.encode().unwrap()).unwrap(),
            original
        );
        let mut bad = original.encode().unwrap();
        bad[127] = 1;
        assert!(DirectoryEntry::decode(&bad).is_err());
        bad = original.encode().unwrap();
        bad[8 + 36] = 1;
        assert!(DirectoryEntry::decode(&bad).is_err());
        let mut store = Store::default();
        let root = build(&mut store, (0..70).map(|n| n * 1_000_000_000));
        store.reads = 0;
        let found = root.get_raw(&mut store, 69_000_000_000).unwrap().unwrap();
        assert_eq!(found.source.record_len, 65_537);
        assert!(store.reads <= 64 * 12);
        // Store has ONLY metadata pages: successful lookup proves no source read.
        assert!(root.get_raw(&mut store, 1).unwrap().is_none());
        assert!(root.next_raw(&mut store, Some(u64::MAX)).unwrap().is_none());
        assert_eq!(
            root.next_raw(&mut store, Some(0))
                .unwrap()
                .unwrap()
                .source
                .object,
            1_000_000_000
        );
        assert!(root.contains_source(&mut store, found.source).unwrap());
        let mut stale = found.source;
        stale.generation += 1;
        assert!(!root.contains_source(&mut store, stale).unwrap());
    }

    #[test]
    fn directory_snapshot_cursor_budget_errors_and_missing_pages() {
        let mut store = Store::default();
        let root = build(&mut store, [0, 1_000_000_000, 1u64 << 55]);
        let mut cursor = DirectoryCursor::default();
        let mut visits = Vec::new();
        assert!(
            !cursor
                .step(&mut store, root, 1, &mut |e| {
                    visits.push(e.source.object);
                    Ok(())
                })
                .unwrap()
        );
        assert_eq!(visits, [0]);
        let changed = build(&mut store, [7]);
        assert!(
            cursor
                .step(&mut store, changed, 1, &mut |_| Ok(()))
                .is_err()
        );
        assert!(
            cursor
                .step(&mut store, root, 1, &mut |_| bail!("missing live page"))
                .is_err()
        );
        assert!(
            !cursor
                .step(&mut store, root, 1, &mut |e| {
                    visits.push(e.source.object);
                    Ok(())
                })
                .unwrap()
        );
        assert_eq!(visits, [0, 1_000_000_000]);
        assert!(cursor.step(&mut store, root, 1, &mut |_| Ok(())).unwrap());
        let wrong_count = DirectoryRoot { count: 0, ..root };
        assert!(wrong_count.get_raw(&mut store, 0).is_err());
        let original = store.pages.remove(&root.root).unwrap();
        assert!(root.get_raw(&mut store, 0).is_err());
        let mut corrupt = original;
        corrupt[32] ^= 1;
        store.pages.insert(root.root, corrupt);
        assert!(root.get_raw(&mut store, 0).is_err());
    }

    #[test]
    fn directory_snapshot_membership_empty_and_orphan_attempt() {
        let mut store = Store::default();
        let root = build(&mut store, 0..70);
        let current_pages = store.pages.keys().copied().collect::<Vec<_>>();
        let orphan = build(&mut store, 0..70);
        for page in current_pages {
            store.reads = 0;
            assert!(root.contains_page_ref(&mut store, page).unwrap());
            assert!(store.reads <= 12);
        }
        assert!(!root.contains_page_ref(&mut store, orphan.root).unwrap());
        let empty = build(&mut store, []);
        assert_eq!(empty.count, 0);
        assert!(empty.get_raw(&mut store, 0).unwrap().is_none());
        assert!(empty.contains_page_ref(&mut store, empty.root).unwrap());
        assert!(!empty.contains_page_ref(&mut store, root.root).unwrap());
        let mut cuts = ContextBuilder::new(ContextTag::DirectoryCuts);
        let cuts = cuts.finish(&mut store).unwrap();
        assert!(!root.contains_page_ref(&mut store, cuts).unwrap());
        assert!(
            DirectoryRoot {
                root: cuts,
                count: 0
            }
            .validate(&mut store)
            .is_err()
        );
    }

    #[test]
    fn directory_snapshot_builder_rejects_duplicates_and_uncertain_append() {
        let mut store = Store::default();
        let mut builder = DirectoryBuilder::new();
        builder.push(&mut store, entry(4)).unwrap();
        assert!(builder.push(&mut store, entry(4)).is_err());
        assert!(builder.finish(&mut store).is_err());
        let mut builder = DirectoryBuilder::new();
        builder.push(&mut store, entry(4)).unwrap();
        assert!(builder.push(&mut store, entry(3)).is_err());
        let mut builder = DirectoryBuilder::new();
        builder.push(&mut store, entry(0)).unwrap();
        store.fail_append = true;
        assert!(builder.finish(&mut store).is_err());
        store.fail_append = false;
        assert!(builder.finish(&mut store).is_err());
    }
}
