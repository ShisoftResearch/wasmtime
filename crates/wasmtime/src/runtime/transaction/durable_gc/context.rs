//! Positional immutable metadata trees. Logical positions make physical
//! dependency lookup bounded even when aborted captures reuse an epoch/sequence.
//! A PGC or directory manifest publishes its respective tagged trees; appending
//! a tree grants no authority. Directory/Cuts builders must use the dedicated
//! directory page store. One fixed publication cut must protect retirement.

use super::page_store::{GcPageRef, GcPageStore};
use crate::{Result, ensure};
use alloc::vec::Vec;

pub const LEAF_BYTES: usize = 4096;
const FANOUT: usize = 64;
const MAX_LEVEL: u8 = 9;
const HEADER: usize = 32;
const CHECKSUM: usize = 8;
const FRAME: usize = 44;
const MAX_PAGE: usize = HEADER + FANOUT * GcPageRef::ENCODED_LEN + CHECKSUM;
/// One write (at most one leaf) or finish fits this encoded append-byte bound.
pub const MAX_STEP_BYTES: usize = 64 * 1024;
/// Conservative builder-owned buffers including an ancestor-encoding cascade.
/// Capture releases these before the paged collector is constructed.
pub const MAX_BUILDER_BYTES: usize = 128 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ContextTag {
    Roots = 1,
    Frontier = 2,
    Directory = 3,
    DirectoryCuts = 4,
}

#[derive(Clone, Copy, Debug)]
struct Header {
    tag: ContextTag,
    level: u8,
    start: u64,
    span: u64,
    len: u64,
}
impl Header {
    fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(if self.level == 0 { b"RGL5" } else { b"RGI5" });
        out.push(self.tag as u8);
        out.push(self.level);
        out.extend_from_slice(&[0, 0]);
        for n in [self.start, self.span, self.len] {
            out.extend_from_slice(&n.to_le_bytes());
        }
    }
    fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            (HEADER + CHECKSUM..=MAX_PAGE).contains(&bytes.len()) && is_context_page(bytes),
            "invalid positional GC context framing"
        );
        let end = bytes.len() - CHECKSUM;
        ensure!(
            super::checksum(&bytes[..end]) == u64::from_le_bytes(bytes[end..].try_into().unwrap()),
            "GC context checksum mismatch"
        );
        let tag = match bytes[4] {
            1 => ContextTag::Roots,
            2 => ContextTag::Frontier,
            3 => ContextTag::Directory,
            4 => ContextTag::DirectoryCuts,
            _ => crate::bail!("unknown GC context tree tag"),
        };
        let h = Self {
            tag,
            level: bytes[5],
            start: u64_at(bytes, 8),
            span: u64_at(bytes, 16),
            len: u64_at(bytes, 24),
        };
        ensure!(
            bytes[6..8] == [0, 0]
                && h.level <= MAX_LEVEL
                && (bytes.starts_with(b"RGL5") == (h.level == 0)),
            "invalid GC context level"
        );
        h.start
            .checked_add(h.len)
            .ok_or_else(|| crate::format_err!("GC context range overflow"))?;
        if h.level == 0 {
            ensure!(
                h.span == 0
                    && h.start % LEAF_BYTES as u64 == 0
                    && h.len <= LEAF_BYTES as u64
                    && bytes.len() == HEADER + h.len as usize + CHECKSUM,
                "invalid GC context leaf coverage"
            );
        } else {
            ensure!(
                h.span == span(h.level)? && h.len > 0,
                "invalid GC context index span"
            );
            match h.span.checked_mul(FANOUT as u64) {
                Some(capacity) => ensure!(
                    h.start % capacity == 0 && h.len <= capacity,
                    "invalid GC context index alignment"
                ),
                None => ensure!(h.start == 0, "invalid wide GC context root"),
            }
            let count = h.len.div_ceil(h.span);
            ensure!(
                (1..=FANOUT as u64).contains(&count)
                    && bytes.len() == HEADER + count as usize * GcPageRef::ENCODED_LEN + CHECKSUM,
                "invalid GC context index coverage"
            );
            for i in 0..count as usize {
                child_ref(bytes, i)?;
            }
        }
        Ok(h)
    }
    fn check_child(self, child: Self, slot: usize) -> Result<()> {
        let delta = (slot as u64)
            .checked_mul(self.span)
            .ok_or_else(|| crate::format_err!("GC context child range overflow"))?;
        ensure!(
            self.level > 0
                && child.tag == self.tag
                && child.level + 1 == self.level
                && delta < self.len
                && child.start
                    == self
                        .start
                        .checked_add(delta)
                        .ok_or_else(|| crate::format_err!("GC context child range overflow"))?
                && child.len == self.span.min(self.len - delta),
            "GC context child coverage mismatch"
        );
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Child {
    reference: GcPageRef,
    start: u64,
    len: u64,
}

/// A bounded append-only builder. A write accepts at most LEAF_BYTES input;
/// finish appends at most a leaf and ten bounded indexes. Any failure stops the
/// builder, including an append that succeeded before returning an error.
pub struct ContextBuilder {
    tag: ContextTag,
    leaf: Vec<u8>,
    levels: Vec<Vec<Child>>,
    length: u64,
    pub count: u64,
    pub bytes_written: u64,
    root: Option<GcPageRef>,
    poisoned: bool,
}
impl ContextBuilder {
    pub fn new(tag: ContextTag) -> Self {
        Self {
            tag,
            leaf: Vec::new(),
            levels: Vec::new(),
            length: 0,
            count: 0,
            bytes_written: 0,
            root: None,
            poisoned: false,
        }
    }
    pub fn push(&mut self, store: &mut impl GcPageStore, object: u64) -> Result<()> {
        let count = self
            .count
            .checked_add(1)
            .ok_or_else(|| crate::format_err!("GC root count overflow"))?;
        self.write(store, &object.to_le_bytes())?;
        self.count = count;
        Ok(())
    }
    pub fn write(&mut self, store: &mut impl GcPageStore, bytes: &[u8]) -> Result<()> {
        ensure!(
            !self.poisoned && self.root.is_none(),
            "GC context builder is sealed or requires restart"
        );
        ensure!(
            bytes.len() <= LEAF_BYTES,
            "GC context input exceeds one bounded leaf"
        );
        let result = self.write_inner(store, bytes);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn write_inner(&mut self, store: &mut impl GcPageStore, mut bytes: &[u8]) -> Result<()> {
        while !bytes.is_empty() {
            let take = bytes.len().min(LEAF_BYTES - self.leaf.len());
            self.length = self
                .length
                .checked_add(take as u64)
                .ok_or_else(|| crate::format_err!("GC context length overflow"))?;
            self.leaf.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.leaf.len() == LEAF_BYTES {
                self.flush_leaf(store)?;
            }
        }
        Ok(())
    }
    fn append(&mut self, store: &mut impl GcPageStore, mut bytes: Vec<u8>) -> Result<GcPageRef> {
        let sum = super::checksum(&bytes);
        bytes.extend_from_slice(&sum.to_le_bytes());
        let reference = store.append_page(&bytes)?;
        reference.validate()?;
        ensure!(
            reference.kind == 0 && reference.len as usize == bytes.len() + FRAME,
            "GC context sink returned invalid page address"
        );
        self.bytes_written = self
            .bytes_written
            .checked_add(reference.len as u64)
            .ok_or_else(|| crate::format_err!("GC context write count overflow"))?;
        Ok(reference)
    }
    fn flush_leaf(&mut self, store: &mut impl GcPageStore) -> Result<()> {
        let len = self.leaf.len() as u64;
        let start = self.length - len;
        let mut bytes = Vec::with_capacity(HEADER + self.leaf.len() + CHECKSUM);
        Header {
            tag: self.tag,
            level: 0,
            start,
            span: 0,
            len,
        }
        .encode(&mut bytes);
        bytes.extend_from_slice(&self.leaf);
        let reference = self.append(store, bytes)?;
        self.leaf.clear();
        self.insert(
            store,
            0,
            Child {
                reference,
                start,
                len,
            },
        )
    }
    fn insert(&mut self, store: &mut impl GcPageStore, level: usize, child: Child) -> Result<()> {
        ensure!(
            level <= MAX_LEVEL as usize,
            "GC context tree exceeds u64 address space"
        );
        if self.levels.len() <= level {
            self.levels.push(Vec::new());
        }
        self.levels[level].push(child);
        if self.levels[level].len() == FANOUT {
            self.flush_level(store, level)?;
        }
        Ok(())
    }
    fn flush_level(&mut self, store: &mut impl GcPageStore, level: usize) -> Result<()> {
        ensure!(
            level < MAX_LEVEL as usize,
            "GC context tree exceeds u64 address space"
        );
        let children = core::mem::take(&mut self.levels[level]);
        ensure!(!children.is_empty(), "empty GC context index");
        let start = children[0].start;
        let len = children
            .iter()
            .try_fold(0u64, |n, c| n.checked_add(c.len))
            .ok_or_else(|| crate::format_err!("GC context index length overflow"))?;
        let header = Header {
            tag: self.tag,
            level: level as u8 + 1,
            start,
            span: span(level as u8 + 1)?,
            len,
        };
        let mut bytes =
            Vec::with_capacity(HEADER + children.len() * GcPageRef::ENCODED_LEN + CHECKSUM);
        header.encode(&mut bytes);
        for (i, child) in children.into_iter().enumerate() {
            let child_header = Header {
                tag: self.tag,
                level: level as u8,
                start: child.start,
                span: if level == 0 { 0 } else { span(level as u8)? },
                len: child.len,
            };
            header.check_child(child_header, i)?;
            bytes.extend_from_slice(&child.reference.encode());
        }
        let reference = self.append(store, bytes)?;
        self.insert(
            store,
            level + 1,
            Child {
                reference,
                start,
                len,
            },
        )
    }
    pub fn finish(&mut self, store: &mut impl GcPageStore) -> Result<GcPageRef> {
        ensure!(!self.poisoned, "GC context builder requires restart");
        if let Some(root) = self.root {
            return Ok(root);
        }
        let result = self.finish_inner(store);
        match result {
            Ok(root) => {
                self.root = Some(root);
                Ok(root)
            }
            Err(e) => {
                self.poisoned = true;
                Err(e)
            }
        }
    }
    fn finish_inner(&mut self, store: &mut impl GcPageStore) -> Result<GcPageRef> {
        if !self.leaf.is_empty() || self.levels.is_empty() {
            self.flush_leaf(store)?;
        }
        for level in 0..=MAX_LEVEL as usize {
            if self.levels.len() <= level {
                break;
            }
            if self.levels[level].is_empty() {
                continue;
            }
            if self.levels[level].len() == 1
                && self.levels.iter().skip(level + 1).all(Vec::is_empty)
            {
                ensure!(
                    self.levels[level][0].start == 0 && self.levels[level][0].len == self.length,
                    "incomplete GC context root"
                );
                return Ok(self.levels[level][0].reference);
            }
            self.flush_level(store, level)?;
        }
        crate::bail!("GC context tree exceeds u64 address space")
    }
    pub fn release_buffers(&mut self) -> Result<()> {
        ensure!(
            self.root.is_some() && !self.poisoned,
            "cannot release an unsealed GC context builder"
        );
        self.leaf = Vec::new();
        self.levels = Vec::new();
        Ok(())
    }
    pub fn buffered_bytes(&self) -> usize {
        self.leaf.capacity()
            + self.levels.capacity() * core::mem::size_of::<Vec<Child>>()
            + self
                .levels
                .iter()
                .map(|v| v.capacity() * core::mem::size_of::<Child>())
                .sum::<usize>()
    }
}

pub fn is_context_page(bytes: &[u8]) -> bool {
    bytes.starts_with(b"RGL5") || bytes.starts_with(b"RGI5")
}
fn span(level: u8) -> Result<u64> {
    ensure!(
        (1..=MAX_LEVEL).contains(&level),
        "invalid GC context span level"
    );
    (LEAF_BYTES as u64)
        .checked_mul(
            (FANOUT as u64)
                .checked_pow(u32::from(level) - 1)
                .ok_or_else(|| crate::format_err!("GC context span overflow"))?,
        )
        .ok_or_else(|| crate::format_err!("GC context span overflow"))
}
fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}
fn child_ref(bytes: &[u8], slot: usize) -> Result<GcPageRef> {
    let at = HEADER + slot * GcPageRef::ENCODED_LEN;
    let reference = GcPageRef::decode(
        bytes
            .get(at..at + GcPageRef::ENCODED_LEN)
            .ok_or_else(|| crate::format_err!("missing GC context child reference"))?,
    )?;
    ensure!(reference.kind == 0, "manifest used as a GC context child");
    Ok(reference)
}
fn read(store: &mut impl GcPageStore, reference: GcPageRef) -> Result<(Header, Vec<u8>)> {
    reference.validate()?;
    ensure!(reference.kind == 0, "manifest used as GC context page");
    // Reject malformed known-tree references before the backend allocates its
    // addressed-record buffers. Header decoding alone would reject too late.
    ensure!(
        (HEADER + CHECKSUM + FRAME..=MAX_PAGE + FRAME).contains(&(reference.len as usize)),
        "GC context reference exceeds bounded page framing"
    );
    let bytes = store.read_page(reference)?;
    let header = Header::decode(&bytes)?;
    Ok((header, bytes))
}

pub fn blob_len(store: &mut impl GcPageStore, reference: GcPageRef) -> Result<u64> {
    let (h, _) = read(store, reference)?;
    ensure!(h.start == 0, "GC context root does not cover byte zero");
    Ok(h.len)
}

/// Validate the tagged root and return its logical byte length with one read.
/// Descendant coverage/checksums are validated lazily by addressed reads.
pub fn tagged_blob_len(
    store: &mut impl GcPageStore,
    reference: GcPageRef,
    tag: ContextTag,
) -> Result<u64> {
    let (header, _) = read_tagged_root(store, reference, tag)?;
    Ok(header.len)
}

fn read_tagged_root(
    store: &mut impl GcPageStore,
    reference: GcPageRef,
    tag: ContextTag,
) -> Result<(Header, Vec<u8>)> {
    let (header, bytes) = read(store, reference)?;
    ensure!(
        header.start == 0 && header.tag == tag,
        "GC context root tag/coverage mismatch"
    );
    Ok((header, bytes))
}

/// At most ten addressed pages; no whole-blob materialization. The returned
/// bytes are just one leaf and the offset within that leaf, as required by the
/// runtime's prefetched root graph adapter.
pub fn read_blob_leaf(
    store: &mut impl GcPageStore,
    reference: GcPageRef,
    offset: u64,
) -> Result<(Vec<u8>, usize)> {
    read_blob_leaf_inner(store, reference, None, offset)
}

/// Read one bounded leaf through a root with the expected semantic tag. Every
/// followed child must inherit that tag and match its parent's positional range.
/// At most ten reads; empty trees allow offset zero and return an empty leaf.
pub fn read_tagged_blob_leaf(
    store: &mut impl GcPageStore,
    reference: GcPageRef,
    tag: ContextTag,
    offset: u64,
) -> Result<(Vec<u8>, usize)> {
    read_blob_leaf_inner(store, reference, Some(tag), offset)
}

fn read_blob_leaf_inner(
    store: &mut impl GcPageStore,
    mut reference: GcPageRef,
    tag: Option<ContextTag>,
    offset: u64,
) -> Result<(Vec<u8>, usize)> {
    let mut expected: Option<(Header, usize)> = None;
    for _ in 0..=MAX_LEVEL {
        let (header, bytes) = read(store, reference)?;
        if let Some((parent, slot)) = expected {
            parent.check_child(header, slot)?;
        } else {
            ensure!(
                header.start == 0 && tag.is_none_or(|tag| tag == header.tag),
                "invalid GC context root tag/coverage"
            );
        }
        ensure!(
            offset >= header.start && offset - header.start <= header.len,
            "GC context cursor outside page coverage"
        );
        if header.level == 0 {
            return Ok((
                bytes[HEADER..bytes.len() - CHECKSUM].to_vec(),
                (offset - header.start) as usize,
            ));
        }
        ensure!(
            offset - header.start < header.len,
            "GC context cursor at index end"
        );
        let slot = ((offset - header.start) / header.span) as usize;
        reference = child_ref(&bytes, slot)?;
        expected = Some((header, slot));
    }
    crate::bail!("GC context exceeds maximum depth")
}

/// A candidate's tag/level/start identifies exactly one position in a current
/// tree. Compare physical refs at that position. An orphaned failed attempt is
/// false even with identical epoch, sequence, tag, and payload bytes. Maximum
/// reads are candidate plus ten current pages. Unknown formats remain retained.
pub fn contains_page_ref(
    store: &mut impl GcPageStore,
    roots: GcPageRef,
    frontier: GcPageRef,
    candidate: GcPageRef,
) -> Result<bool> {
    // An oversized candidate cannot be a valid context page. Its format is
    // unknown, so retain it without allocating backend buffers to inspect it.
    if candidate.kind != 0 || candidate.len as usize > MAX_PAGE + FRAME {
        return Ok(true);
    }
    let bytes = store.read_page(candidate)?;
    if !is_context_page(&bytes) {
        return Ok(true);
    }
    let target = Header::decode(&bytes)?;
    let reference = match target.tag {
        ContextTag::Roots => roots,
        ContextTag::Frontier => frontier,
        // These belong to a separately published directory checkpoint. PGC
        // retirement has no authority to classify them as abandoned context.
        ContextTag::Directory | ContextTag::DirectoryCuts => return Ok(true),
    };
    let root = read_tagged_root(store, reference, target.tag)?;
    contains_position(store, reference, root, target, candidate)
}

/// Exact physical membership in one tagged tree, in at most eleven reads.
/// The supplied root is validated even when the candidate has another tag.
/// Known other tags are not members; unknown formats/non-page refs are retained
/// conservatively. Retirement of a directory stream must protect BOTH its
/// Directory and DirectoryCuts trees (and separately protect manifest records).
pub fn contains_tagged_page_ref(
    store: &mut impl GcPageStore,
    root: GcPageRef,
    tag: ContextTag,
    candidate: GcPageRef,
) -> Result<bool> {
    let root_page = read_tagged_root(store, root, tag)?;
    if candidate.kind != 0 || candidate.len as usize > MAX_PAGE + FRAME {
        return Ok(true);
    }
    let bytes = store.read_page(candidate)?;
    if !is_context_page(&bytes) {
        return Ok(true);
    }
    let target = Header::decode(&bytes)?;
    if target.tag != tag {
        return Ok(false);
    }
    contains_position(store, root, root_page, target, candidate)
}

fn contains_position(
    store: &mut impl GcPageStore,
    mut reference: GcPageRef,
    root: (Header, Vec<u8>),
    target: Header,
    candidate: GcPageRef,
) -> Result<bool> {
    let (mut current, mut bytes) = root;
    let mut expected: Option<(Header, usize)> = None;
    for _ in 0..=MAX_LEVEL {
        if let Some((parent, slot)) = expected {
            parent.check_child(current, slot)?;
        } else {
            ensure!(
                current.start == 0 && current.tag == target.tag,
                "GC context root tag/coverage mismatch"
            );
        }
        if reference == candidate {
            return Ok(true);
        }
        if current.level <= target.level
            || target.start < current.start
            || target.start - current.start >= current.len
        {
            return Ok(false);
        }
        let slot = ((target.start - current.start) / current.span) as usize;
        reference = child_ref(&bytes, slot)?;
        expected = Some((current, slot));
        (current, bytes) = read(store, reference)?;
    }
    crate::bail!("GC dependency lookup exceeds maximum depth")
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;
    use alloc::vec;

    #[derive(Default)]
    struct Store {
        pages: BTreeMap<GcPageRef, Vec<u8>>,
        next: u32,
        sequence: u64,
        calls: usize,
        reads: usize,
        fail: Option<(usize, bool)>,
    }
    impl GcPageStore for Store {
        fn read_page(&mut self, reference: GcPageRef) -> Result<Vec<u8>> {
            self.reads += 1;
            self.pages
                .get(&reference)
                .cloned()
                .ok_or_else(|| crate::format_err!("missing context page"))
        }
        fn append_page(&mut self, bytes: &[u8]) -> Result<GcPageRef> {
            self.calls += 1;
            let fail = self.fail.filter(|(at, _)| *at == self.calls);
            if fail == Some((self.calls, false)) {
                crate::bail!("injected before append");
            }
            self.next += 1;
            let reference = GcPageRef {
                incarnation_high: 1,
                incarnation_low: 0,
                region: 0,
                chunk: self.next,
                block: self.next,
                generation: 1,
                offset: 0,
                len: (bytes.len() + FRAME) as u32,
                stream: 3,
                txid: self.sequence as u32,
                epoch: 7,
                sequence: self.sequence,
                checksum: super::super::checksum(bytes) as u32,
                kind: 0,
            };
            self.sequence += 1;
            self.pages.insert(reference, bytes.to_vec());
            if fail == Some((self.calls, true)) {
                crate::bail!("injected after append");
            }
            Ok(reference)
        }
        fn publish(&mut self, _: &[u8]) -> Result<GcPageRef> {
            crate::bail!("context cannot publish")
        }
    }
    fn build(store: &mut Store, tag: ContextTag, bytes: &[u8]) -> Result<GcPageRef> {
        let mut builder = ContextBuilder::new(tag);
        for part in bytes.chunks(LEAF_BYTES) {
            let before = builder.bytes_written;
            builder.write(store, part)?;
            assert!(builder.bytes_written - before <= MAX_STEP_BYTES as u64);
            assert!(
                builder.buffered_bytes() + (MAX_LEVEL as usize + 1) * MAX_PAGE < MAX_BUILDER_BYTES
            );
        }
        let before = builder.bytes_written;
        let root = builder.finish(store)?;
        assert!(builder.bytes_written - before <= MAX_STEP_BYTES as u64);
        let calls = store.calls;
        assert_eq!(builder.finish(store)?, root);
        assert_eq!(store.calls, calls);
        builder.release_buffers()?;
        assert_eq!(builder.buffered_bytes(), 0);
        Ok(root)
    }

    #[test]
    fn context_positional_boundaries_and_bounded_work() {
        let bytes: Vec<_> = (0..LEAF_BYTES * 66 + 17).map(|i| (i % 251) as u8).collect();
        let mut store = Store::default();
        let root = build(&mut store, ContextTag::Roots, &bytes).unwrap();
        assert_eq!(blob_len(&mut store, root).unwrap(), bytes.len() as u64);
        for offset in [0, 4095, 4096, 64 * 4096 - 1, 64 * 4096, bytes.len() - 1] {
            let before = store.reads;
            let (leaf, at) = read_blob_leaf(&mut store, root, offset as u64).unwrap();
            assert_eq!(leaf[at], bytes[offset]);
            assert!(store.reads - before <= MAX_LEVEL as usize + 1);
        }
        let empty = build(&mut store, ContextTag::Frontier, &[]).unwrap();
        assert_eq!(blob_len(&mut store, empty).unwrap(), 0);
        assert_eq!(read_blob_leaf(&mut store, empty, 0).unwrap(), (vec![], 0));
        let refs: Vec<_> = store.pages.keys().copied().collect();
        for reference in refs {
            let before = store.reads;
            assert!(contains_page_ref(&mut store, root, empty, reference).unwrap());
            assert!(store.reads - before <= MAX_LEVEL as usize + 2);
        }
    }

    #[test]
    fn context_every_append_abort_same_epoch_retry_drops_orphans() {
        let bytes = vec![0x5a; LEAF_BYTES * 66 + 17];
        let mut baseline = Store::default();
        build(&mut baseline, ContextTag::Roots, &bytes).unwrap();
        let calls = baseline.calls;
        for after in [false, true] {
            for at in 1..=calls {
                let mut store = Store {
                    fail: Some((at, after)),
                    ..Default::default()
                };
                let mut builder = ContextBuilder::new(ContextTag::Roots);
                let result = (|| -> Result<()> {
                    for part in bytes.chunks(LEAF_BYTES) {
                        builder.write(&mut store, part)?;
                    }
                    builder.finish(&mut store)?;
                    Ok(())
                })();
                assert!(result.is_err());
                assert!(builder.finish(&mut store).is_err());
                let orphaned: Vec<_> = store.pages.keys().copied().collect();
                // A fresh capture can reuse epoch and logical sequence; physical
                // refs and the newly published context roots distinguish authority.
                store.fail = None;
                store.sequence = 0;
                let roots = build(&mut store, ContextTag::Roots, &bytes).unwrap();
                let frontier = build(&mut store, ContextTag::Frontier, b"current cut").unwrap();
                for orphan in &orphaned {
                    let before = store.reads;
                    assert!(
                        !contains_page_ref(&mut store, roots, frontier, *orphan).unwrap(),
                        "orphan at {at}"
                    );
                    assert!(store.reads - before <= MAX_LEVEL as usize + 2);
                }
                // Simulated physical removal of every obsolete attempt page must
                // leave the successful root and its descendants readable.
                for orphan in orphaned {
                    store.pages.remove(&orphan);
                }
                assert_eq!(blob_len(&mut store, roots).unwrap(), bytes.len() as u64);
                assert_eq!(
                    read_blob_leaf(&mut store, roots, (bytes.len() - 1) as u64)
                        .unwrap()
                        .0
                        .last(),
                    Some(&0x5a)
                );
            }
        }
    }

    #[test]
    fn context_tags_shared_pages_and_missing_child_fail_closed() {
        let mut store = Store::default();
        let bytes = vec![42; LEAF_BYTES + 7];
        let roots = build(&mut store, ContextTag::Roots, &bytes).unwrap();
        let old_frontier = build(&mut store, ContextTag::Frontier, b"old").unwrap();
        let frontier = build(&mut store, ContextTag::Frontier, b"new").unwrap();
        assert!(!contains_page_ref(&mut store, roots, frontier, old_frontier).unwrap());
        assert!(contains_page_ref(&mut store, roots, frontier, roots).unwrap());
        assert!(contains_page_ref(&mut store, roots, frontier, frontier).unwrap());
        assert!(contains_page_ref(&mut store, frontier, roots, old_frontier).is_err());
        let root_bytes = store.pages[&roots].clone();
        let child = child_ref(&root_bytes, 0).unwrap();
        let orphan = build(&mut store, ContextTag::Roots, &vec![1; LEAF_BYTES]).unwrap();
        store.pages.remove(&child);
        assert!(read_blob_leaf(&mut store, roots, 0).is_err());
        assert!(contains_page_ref(&mut store, roots, frontier, orphan).is_err());
        let mut malformed = root_bytes[..root_bytes.len() - CHECKSUM].to_vec();
        malformed[8..16].copy_from_slice(&1u64.to_le_bytes());
        let sum = super::super::checksum(&malformed);
        malformed.extend_from_slice(&sum.to_le_bytes());
        assert!(Header::decode(&malformed).is_err());
    }

    #[test]
    fn context_directory_tagged_access_and_membership_are_bounded() {
        let mut store = Store::default();
        let bytes: Vec<_> = (0..LEAF_BYTES * 66 + 17).map(|i| (i % 251) as u8).collect();
        let directory = build(&mut store, ContextTag::Directory, &bytes).unwrap();
        let cuts = build(&mut store, ContextTag::DirectoryCuts, &bytes).unwrap();
        let references: Vec<_> = store.pages.keys().copied().collect();
        for (tag, root, other) in [
            (ContextTag::Directory, directory, cuts),
            (ContextTag::DirectoryCuts, cuts, directory),
        ] {
            let before = store.reads;
            assert_eq!(
                tagged_blob_len(&mut store, root, tag).unwrap(),
                bytes.len() as u64
            );
            assert_eq!(store.reads - before, 1);
            assert!(tagged_blob_len(&mut store, other, tag).is_err());
            assert!(read_tagged_blob_leaf(&mut store, other, tag, 0).is_err());
            assert!(contains_tagged_page_ref(&mut store, other, tag, root).is_err());
            for offset in [0, 4095, 4096, 64 * 4096 - 1, 64 * 4096, bytes.len() - 1] {
                let before = store.reads;
                let (leaf, at) =
                    read_tagged_blob_leaf(&mut store, root, tag, offset as u64).unwrap();
                assert_eq!(leaf[at], bytes[offset]);
                assert!(store.reads - before <= MAX_LEVEL as usize + 1);
            }
            assert!(read_tagged_blob_leaf(&mut store, root, tag, u64::MAX).is_err());
            for candidate in &references {
                let belongs = Header::decode(&store.pages[candidate]).unwrap().tag == tag;
                let before = store.reads;
                assert_eq!(
                    contains_tagged_page_ref(&mut store, root, tag, *candidate).unwrap(),
                    belongs
                );
                assert!(store.reads - before <= MAX_LEVEL as usize + 2);
            }
            let empty = build(&mut store, tag, &[]).unwrap();
            assert_eq!(tagged_blob_len(&mut store, empty, tag).unwrap(), 0);
            assert_eq!(
                read_tagged_blob_leaf(&mut store, empty, tag, 0).unwrap(),
                (vec![], 0)
            );
            assert!(contains_tagged_page_ref(&mut store, empty, tag, empty).unwrap());
            assert!(!contains_tagged_page_ref(&mut store, root, tag, empty).unwrap());
        }
        let roots = build(&mut store, ContextTag::Roots, &[]).unwrap();
        let frontier = build(&mut store, ContextTag::Frontier, &[]).unwrap();
        // PGC history has no authority over either directory tree.
        for reference in references {
            assert!(contains_page_ref(&mut store, roots, frontier, reference).unwrap());
        }
        let unknown = store.append_page(b"unknown format").unwrap();
        assert!(
            contains_tagged_page_ref(&mut store, directory, ContextTag::Directory, unknown)
                .unwrap()
        );
        // Unknown candidates do not bypass validation of the authoritative root.
        assert!(
            contains_tagged_page_ref(&mut store, cuts, ContextTag::Directory, unknown).is_err()
        );
    }

    #[test]
    fn context_directory_abort_retry_exact_refs_drop_old_attempts() {
        let bytes = vec![0x65; LEAF_BYTES * 2 + 17];
        for tag in [ContextTag::Directory, ContextTag::DirectoryCuts] {
            let mut baseline = Store::default();
            build(&mut baseline, tag, &bytes).unwrap();
            for after in [false, true] {
                for at in 1..=baseline.calls {
                    let mut store = Store {
                        fail: Some((at, after)),
                        ..Default::default()
                    };
                    assert!(build(&mut store, tag, &bytes).is_err());
                    let orphans: Vec<_> = store.pages.keys().copied().collect();
                    store.fail = None;
                    store.sequence = 0;
                    let root = build(&mut store, tag, &bytes).unwrap();
                    for candidate in orphans {
                        assert!(
                            !contains_tagged_page_ref(&mut store, root, tag, candidate).unwrap()
                        );
                        store.pages.remove(&candidate);
                    }
                    let (leaf, at) =
                        read_tagged_blob_leaf(&mut store, root, tag, (bytes.len() - 1) as u64)
                            .unwrap();
                    assert_eq!(leaf[at], 0x65);
                }
            }
        }
    }

    #[test]
    fn context_directory_rejects_missing_corrupt_and_cross_tag_children() {
        let mut store = Store::default();
        let bytes = vec![42; LEAF_BYTES + 7];
        let directory = build(&mut store, ContextTag::Directory, &bytes).unwrap();
        let cuts = build(&mut store, ContextTag::DirectoryCuts, &bytes).unwrap();
        let orphan = build(&mut store, ContextTag::Directory, &vec![1; LEAF_BYTES]).unwrap();
        let original = store.pages[&directory].clone();
        let child = child_ref(&original, 0).unwrap();
        let child_bytes = store.pages.remove(&child).unwrap();
        assert!(read_tagged_blob_leaf(&mut store, directory, ContextTag::Directory, 0).is_err());
        assert!(
            contains_tagged_page_ref(&mut store, directory, ContextTag::Directory, orphan).is_err()
        );
        store.pages.insert(child, child_bytes);
        let foreign_child = child_ref(&store.pages[&cuts], 0).unwrap();
        let mut forged = original.clone();
        forged[HEADER..HEADER + GcPageRef::ENCODED_LEN].copy_from_slice(&foreign_child.encode());
        let end = forged.len() - CHECKSUM;
        let sum = super::super::checksum(&forged[..end]);
        forged[end..].copy_from_slice(&sum.to_le_bytes());
        let crossed = store.append_page(&forged).unwrap();
        assert!(read_tagged_blob_leaf(&mut store, crossed, ContextTag::Directory, 0).is_err());
        assert!(
            contains_tagged_page_ref(&mut store, crossed, ContextTag::Directory, orphan).is_err()
        );
        // A checksum failure at the published root is an error, never empty coverage.
        forged = original;
        forged[HEADER] ^= 1;
        let corrupt = store.append_page(&forged).unwrap();
        assert!(tagged_blob_len(&mut store, corrupt, ContextTag::Directory).is_err());
        store.pages.remove(&directory);
        assert!(tagged_blob_len(&mut store, directory, ContextTag::Directory).is_err());
    }

    #[test]
    fn context_rejects_out_of_bounds_root_refs_before_io() {
        let mut store = Store::default();
        let root = build(&mut store, ContextTag::Directory, &[]).unwrap();
        assert_eq!(root.len as usize, HEADER + CHECKSUM + FRAME);
        for len in [
            0,
            HEADER + CHECKSUM + FRAME - 1,
            MAX_PAGE + FRAME + 1,
            65536,
        ] {
            let invalid = GcPageRef {
                len: len as u32,
                ..root
            };
            let mut reader = BoundedReader::new(&mut store);
            assert!(blob_len(&mut reader, invalid).is_err());
            assert!(tagged_blob_len(&mut reader, invalid, ContextTag::Directory).is_err());
            assert!(read_blob_leaf(&mut reader, invalid, 0).is_err());
            assert!(read_tagged_blob_leaf(&mut reader, invalid, ContextTag::Directory, 0).is_err());
            assert!(reader.requested.is_empty());
        }
        // Both exact framing boundaries remain accepted.
        let mut reader = BoundedReader::new(&mut store);
        assert_eq!(
            tagged_blob_len(&mut reader, root, ContextTag::Directory).unwrap(),
            0
        );
        assert_eq!(reader.requested, [root]);
        let bytes = vec![7; FANOUT * LEAF_BYTES];
        let full = build(&mut store, ContextTag::Directory, &bytes).unwrap();
        assert_eq!(full.len as usize, MAX_PAGE + FRAME);
        let mut reader = BoundedReader::new(&mut store);
        let (leaf, offset) =
            read_tagged_blob_leaf(&mut reader, full, ContextTag::Directory, 0).unwrap();
        assert_eq!(leaf[offset], 7);
        assert_eq!(reader.requested.len(), 2);
    }

    #[test]
    fn context_rejects_out_of_bounds_child_refs_before_child_io() {
        let mut store = Store::default();
        let root = build(&mut store, ContextTag::Directory, &vec![42; LEAF_BYTES + 7]).unwrap();
        let candidate = build(&mut store, ContextTag::Directory, b"orphan").unwrap();
        let original = store.pages[&root].clone();
        let child = child_ref(&original, 0).unwrap();
        for len in [HEADER + CHECKSUM + FRAME - 1, MAX_PAGE + FRAME + 1, 65536] {
            let invalid = GcPageRef {
                len: len as u32,
                ..child
            };
            let mut parent = original.clone();
            parent[HEADER..HEADER + GcPageRef::ENCODED_LEN].copy_from_slice(&invalid.encode());
            let end = parent.len() - CHECKSUM;
            let sum = super::super::checksum(&parent[..end]);
            parent[end..].copy_from_slice(&sum.to_le_bytes());
            let parent = store.append_page(&parent).unwrap();
            let mut reader = BoundedReader::new(&mut store);
            assert!(read_tagged_blob_leaf(&mut reader, parent, ContextTag::Directory, 0).is_err());
            assert_eq!(reader.requested, [parent]);
            reader.requested.clear();
            assert!(
                contains_tagged_page_ref(&mut reader, parent, ContextTag::Directory, candidate)
                    .is_err()
            );
            assert_eq!(reader.requested, [parent, candidate]);
        }
    }

    #[test]
    fn context_oversized_unknown_candidates_are_retained_without_candidate_io() {
        let mut store = Store::default();
        let roots = build(&mut store, ContextTag::Roots, &[]).unwrap();
        let frontier = build(&mut store, ContextTag::Frontier, &[]).unwrap();
        let directory = build(&mut store, ContextTag::Directory, &[]).unwrap();
        for len in [MAX_PAGE + FRAME + 1, 65536] {
            let candidate = GcPageRef {
                len: len as u32,
                ..directory
            };
            let mut reader = BoundedReader::new(&mut store);
            assert!(contains_page_ref(&mut reader, roots, frontier, candidate).unwrap());
            assert!(reader.requested.is_empty());
            assert!(
                contains_tagged_page_ref(&mut reader, directory, ContextTag::Directory, candidate)
                    .unwrap()
            );
            assert_eq!(reader.requested, [directory]);
            reader.requested.clear();
            // Unknown candidates must not bypass validation of a malformed root.
            assert!(
                contains_tagged_page_ref(&mut reader, candidate, ContextTag::Directory, candidate)
                    .is_err()
            );
            assert!(reader.requested.is_empty());
        }
    }

    /// A request outside the context framing limit panics BEFORE the backing
    /// store allocates or reads anything. Recording exact refs also detects
    /// undersized child requests that should have been rejected by the caller.
    struct BoundedReader<'a> {
        store: &'a mut Store,
        requested: Vec<GcPageRef>,
    }
    impl<'a> BoundedReader<'a> {
        fn new(store: &'a mut Store) -> Self {
            Self {
                store,
                requested: Vec::new(),
            }
        }
    }
    impl GcPageStore for BoundedReader<'_> {
        fn read_page(&mut self, reference: GcPageRef) -> Result<Vec<u8>> {
            self.requested.push(reference);
            assert!(
                (HEADER + CHECKSUM + FRAME..=MAX_PAGE + FRAME).contains(&(reference.len as usize)),
                "unbounded context read reached the backend"
            );
            self.store.read_page(reference)
        }
        fn append_page(&mut self, _: &[u8]) -> Result<GcPageRef> {
            crate::bail!("spy reader cannot append")
        }
        fn publish(&mut self, _: &[u8]) -> Result<GcPageRef> {
            crate::bail!("spy reader cannot publish")
        }
    }

    #[test]
    fn context_budget_count_and_seal_guards() {
        let mut store = Store::default();
        let mut builder = ContextBuilder::new(ContextTag::Roots);
        assert!(builder.release_buffers().is_err());
        assert!(builder.write(&mut store, &vec![0; LEAF_BYTES + 1]).is_err());
        for id in 0..513 {
            builder.push(&mut store, id).unwrap();
        }
        assert_eq!(builder.count, 513);
        let root = builder.finish(&mut store).unwrap();
        assert_eq!(blob_len(&mut store, root).unwrap(), 513 * 8);
        assert!(builder.push(&mut store, 99).is_err());
        builder.release_buffers().unwrap();
        assert_eq!(builder.buffered_bytes(), 0);
    }
}
