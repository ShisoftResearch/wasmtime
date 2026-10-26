//! Immutable current-object directory, published only by a directory manifest.
//!
//! Entries contain addresses, not object bytes. In particular, reading an entry
//! must not validate its source: post-checkpoint relocation may already have
//! retired that source. Recovery resolves the protected tail first.
//!
//! Current writers stream a complete sorted snapshot through a stable-key
//! radix tree, reusing exact unchanged page references. Reads still grow with
//! current entries; persisted directory pages follow changed ranges/paths.
//! Version-one positional trees remain readable and migrate on the next capture.

use super::context::{self, ContextTag};
use super::page_store::{GcPageRef, GcPageStore};
use crate::prelude::*;
use crate::runtime::transaction::persist::{DirectorySourceRef, GcPageReader};
use crate::runtime::transaction::region_runtime::PersistentWinnerDirectory;
use crate::runtime::transaction::{ObjectId, PersistentObjectDirectoryEntry};

mod radix;

pub(crate) const ENTRY_BYTES: usize = 128;
pub(crate) const MAX_BUILDER_BYTES: usize = context::MAX_BUILDER_BYTES;
pub(crate) const MAX_STEP_BYTES: usize = context::MAX_STEP_BYTES;
// The smallest supported root is an empty DGI3 index: header, CRC, envelope.
const MIN_ROOT_BYTES: usize = 32 + 4 + 44;
const MAX_ROOT_BYTES: usize = 32 + 64 * GcPageRef::ENCODED_LEN + 8 + 44;

/// Recognize the supported radix namespace without forcing large unknown
/// candidates into a read buffer. Required references are validated by lookup.
pub(crate) fn is_stable_key_page_ref(
    store: &mut impl GcPageStore,
    reference: GcPageRef,
) -> Result<bool> {
    if reference.kind != 0 || reference.len as usize > MAX_ROOT_BYTES {
        return Ok(false);
    }
    reference.validate()?;
    Ok(radix::is_page(&store.read_page(reference)?))
}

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
    fn is_radix(self, store: &mut impl GcPageStore) -> Result<bool> {
        // Both supported root schemas fit this fixed bound. Check before the
        // backend allocates its addressed payload buffer, including corruption.
        self.root.validate()?;
        ensure!(
            self.root.kind == 0
                && (MIN_ROOT_BYTES..=MAX_ROOT_BYTES).contains(&(self.root.len as usize)),
            "directory root exceeds supported framing bounds"
        );
        let bytes = store.read_page(self.root)?;
        if radix::is_page(&bytes) {
            return Ok(true);
        }
        ensure!(
            context::is_context_page(&bytes),
            "unknown directory page format"
        );
        Ok(false)
    }

    /// Checks the declared byte coverage, including the explicit empty tree.
    /// Integrity failures are errors, never evidence that an object is absent.
    pub(crate) fn validate(self, store: &mut impl GcPageStore) -> Result<()> {
        if self.is_radix(store)? {
            return radix::validate(store, self);
        }
        self.validate_legacy(store)
    }

    fn validate_legacy(self, store: &mut impl GcPageStore) -> Result<()> {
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
        if self.is_radix(store)? {
            return radix::entry_at(store, self, ordinal);
        }
        self.entry_at_legacy(store, ordinal)
    }

    fn entry_at_legacy(
        self,
        store: &mut impl GcPageStore,
        ordinal: u64,
    ) -> Result<Option<DirectoryEntry>> {
        self.validate_legacy(store)?;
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
        self.validate_legacy(store)?;
        let (mut lo, mut hi) = (0, self.count);
        // At most 57 ordinal probes because count*128 must fit u64. Including
        // the final ordinal and root checks, <=639 addressed reads per lookup.
        // One logical lookup is NOT a one-page slice-work unit.
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let entry = self
                .entry_at_legacy(store, mid)?
                .context("missing directory ordinal")?;
            if entry.source.object < key || (strict && entry.source.object == key) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        self.entry_at_legacy(store, lo)
    }

    pub(crate) fn get_raw(
        self,
        store: &mut impl GcPageStore,
        object: u64,
    ) -> Result<Option<DirectoryEntry>> {
        if self.is_radix(store)? {
            return radix::get_raw(store, self, object);
        }
        Ok(self
            .lower_bound(store, object, false)?
            .filter(|entry| entry.source.object == object))
    }

    pub(crate) fn next_raw(
        self,
        store: &mut impl GcPageStore,
        after: Option<u64>,
    ) -> Result<Option<DirectoryEntry>> {
        if self.is_radix(store)? {
            return radix::next_raw(store, self, after);
        }
        match after {
            None => self.entry_at_legacy(store, 0),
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
        if self.is_radix(store)? {
            return radix::contains_page_ref(store, self, candidate);
        }
        self.validate_legacy(store)?;
        if is_stable_key_page_ref(store, candidate)? {
            // A positional v1 tree cannot contain a v2 radix child.
            return Ok(false);
        }
        context::contains_tagged_page_ref(store, self.root, ContextTag::Directory, candidate)
    }
}

/// One fixed leaf and a bounded ancestor stack; no directory-sized map/vector.
/// Any failed append poisons the builder. Staged pages never grant authority.
pub(crate) struct DirectoryBuilder {
    tree: radix::RadixBuilder,
}

impl DirectoryBuilder {
    pub(crate) fn new() -> Self {
        Self {
            tree: radix::RadixBuilder::new(None),
        }
    }

    /// Positional v1 roots remain authoritative until this v2 replacement
    /// commits, but their pages cannot be children of the new radix format.
    pub(crate) fn with_previous(
        store: &mut impl GcPageStore,
        previous: Option<DirectoryRoot>,
    ) -> Result<Self> {
        let previous = match previous {
            Some(root) => {
                root.validate(store)?;
                root.is_radix(store)?.then_some(root)
            }
            None => None,
        };
        Ok(Self {
            tree: radix::RadixBuilder::new(previous),
        })
    }
    pub(crate) fn push(
        &mut self,
        store: &mut impl GcPageStore,
        entry: DirectoryEntry,
    ) -> Result<()> {
        self.tree.push(store, entry)
    }
    pub(crate) fn finish(&mut self, store: &mut impl GcPageStore) -> Result<DirectoryRoot> {
        self.tree.finish(store)
    }
    pub(crate) fn release_buffers(&mut self) -> Result<()> {
        self.tree.release_buffers()
    }
    pub(crate) fn buffered_bytes(&self) -> usize {
        self.tree.buffered_bytes()
    }
    pub(crate) fn bytes_written(&self) -> u64 {
        self.tree.bytes_written()
    }
    pub(crate) fn reused_pages(&self) -> u64 {
        self.tree.reused_pages()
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
    use super::super::context::ContextBuilder;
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
            // Format dispatch plus one fixed-height radix path and candidate
            // validation remain bounded independently of directory cardinality.
            assert!(store.reads <= 20);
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
    fn directory_snapshot_reads_positional_v1_and_migrates_once() {
        let mut store = Store::default();
        let ids = [0, 17, 1u64 << 55];
        let mut old = ContextBuilder::new(ContextTag::Directory);
        for id in ids {
            old.write(&mut store, &entry(id).encode().unwrap()).unwrap();
        }
        let legacy = DirectoryRoot {
            root: old.finish(&mut store).unwrap(),
            count: 3,
        };
        let old_pages = store.pages.keys().copied().collect::<Vec<_>>();
        assert!(!legacy.is_radix(&mut store).unwrap());
        for (ordinal, id) in ids.into_iter().enumerate() {
            assert_eq!(
                legacy
                    .entry_at(&mut store, ordinal as u64)
                    .unwrap()
                    .unwrap()
                    .source
                    .object,
                id
            );
        }
        let mut builder = DirectoryBuilder::with_previous(&mut store, Some(legacy)).unwrap();
        for id in ids {
            builder.push(&mut store, entry(id)).unwrap();
        }
        let current = builder.finish(&mut store).unwrap();
        assert!(current.is_radix(&mut store).unwrap());
        assert_eq!(current.count, legacy.count);
        for old_page in old_pages {
            assert!(!current.contains_page_ref(&mut store, old_page).unwrap());
            store.pages.remove(&old_page);
        }
        for id in ids {
            assert_eq!(current.get_raw(&mut store, id).unwrap(), Some(entry(id)));
        }
        let before = store.pages.len();
        let mut unchanged = DirectoryBuilder::with_previous(&mut store, Some(current)).unwrap();
        for id in ids {
            unchanged.push(&mut store, entry(id)).unwrap();
        }
        assert_eq!(unchanged.finish(&mut store).unwrap(), current);
        assert!(unchanged.reused_pages() > 0);
        assert_eq!(store.pages.len(), before);
    }

    #[test]
    fn directory_snapshot_typed_cut_union_reclaims_old_and_orphan_radix_pages() {
        use crate::runtime::transaction::persist::{
            DirectoryCutRoot, directory_checkpoint_contains_page,
        };
        let mut store = Store::default();
        let ids = [0, 1, 32, 1024];
        let previous = build(&mut store, ids);
        let previous_pages = store.pages.keys().copied().collect::<Vec<_>>();
        let mut builder = DirectoryBuilder::with_previous(&mut store, Some(previous)).unwrap();
        for id in ids {
            let mut e = entry(id);
            if id == 0 {
                e.directory_version += 1;
            }
            builder.push(&mut store, e).unwrap();
        }
        let current = builder.finish(&mut store).unwrap();
        let before_orphan = store.pages.len();
        let orphan = build(&mut store, ids);
        assert!(store.pages.len() > before_orphan);
        let mut cuts = ContextBuilder::new(ContextTag::DirectoryCuts);
        let cuts = DirectoryCutRoot {
            root: cuts.finish(&mut store).unwrap(),
            count: 0,
        };
        let mut retained = 0;
        let mut obsolete = 0;
        for page in previous_pages {
            let expected = current.contains_page_ref(&mut store, page).unwrap();
            assert_eq!(
                directory_checkpoint_contains_page(&mut store, current, cuts, page).unwrap(),
                expected
            );
            if expected {
                retained += 1;
            } else {
                obsolete += 1;
            }
        }
        assert!(retained > 0 && obsolete > 0);
        assert!(
            !directory_checkpoint_contains_page(&mut store, current, cuts, orphan.root).unwrap()
        );
        assert!(directory_checkpoint_contains_page(&mut store, current, cuts, cuts.root).unwrap());
        let unknown = store.append_page(b"future-directory-page-format").unwrap();
        assert!(directory_checkpoint_contains_page(&mut store, current, cuts, unknown).unwrap());
        let oversized_unknown = GcPageRef {
            len: MAX_ROOT_BYTES as u32 + 1,
            ..unknown
        };
        assert!(
            directory_checkpoint_contains_page(&mut store, current, cuts, oversized_unknown)
                .unwrap()
        );
        let bad_cuts = DirectoryCutRoot { count: 1, ..cuts };
        assert!(
            directory_checkpoint_contains_page(&mut store, current, bad_cuts, current.root)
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
