//! Stable-ID directory pages. Appending these pages never publishes a root.
//!
//! Prefixes are leaf keys shifted right by four bits per index level. A link
//! binds the exact address and count; pages additionally bind level and prefix.
//! The complete sorted input is the evidence of coverage, including deletions.

use super::super::page_store::{GcPageRef, GcPageStore};
use super::{DirectoryEntry, DirectoryRoot, ENTRY_BYTES};
use crate::prelude::*;
use alloc::vec::Vec;

const LEVELS: u8 = 15;
const HEADER: usize = 32;
const CRC: usize = 4;
const FRAME: usize = 44;
const LINK_BYTES: usize = GcPageRef::ENCODED_LEN + 8;
// DGI2 used all sixteen links. DGI3 stores only bitmap-selected links, with
// the same maximum size, decoded frame capacity, and append-burst ceiling.
const INDEX_BYTES: usize = HEADER + 16 * LINK_BYTES + CRC;
const LEAF_MAX: usize = HEADER + 16 * ENTRY_BYTES + CRC;
const STREAM: u32 = 0x1fff_fffa;
// Even the largest possible cascade is substantially below the capture limit.
const _: () = assert!(LEAF_MAX + FRAME + 15 * (INDEX_BYTES + FRAME) < 64 * 1024);

#[derive(Clone, Copy, Debug)]
struct Link {
    reference: GcPageRef,
    count: u64,
}

struct Node {
    level: u8,
    prefix: u64,
    count: u64,
    bitmap: u16,
    children: [Option<Link>; 16],
    bytes: Vec<u8>,
}

pub(crate) fn is_page(bytes: &[u8]) -> bool {
    bytes.starts_with(b"DGL2") || bytes.starts_with(b"DGI2") || bytes.starts_with(b"DGI3")
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn prefix(key: u64, level: u8) -> u64 {
    key >> (4 * level)
}

fn slot(key: u64, parent_level: u8) -> usize {
    ((key >> (4 * (parent_level - 1))) & 15) as usize
}

fn check_reference(reference: GcPageRef, level: u8) -> Result<()> {
    reference.validate()?;
    ensure!(
        reference.kind == 0 && reference.stream == STREAM,
        "invalid radix page namespace"
    );
    let len = reference.len as usize;
    ensure!(
        if level == 0 {
            (HEADER + CRC + FRAME..=LEAF_MAX + FRAME).contains(&len)
                && (len - HEADER - CRC - FRAME) % ENTRY_BYTES == 0
        } else {
            level <= LEVELS
                && (HEADER + CRC + FRAME..=INDEX_BYTES + FRAME).contains(&len)
                && (len - HEADER - CRC - FRAME) % LINK_BYTES == 0
                && (level == LEVELS || len > HEADER + CRC + FRAME)
        },
        "invalid radix addressed length"
    );
    Ok(())
}

fn same_storage(a: GcPageRef, b: GcPageRef) -> Result<()> {
    ensure!(
        a.incarnation_high == b.incarnation_high
            && a.incarnation_low == b.incarnation_low
            && a.stream == b.stream,
        "radix link crosses storage incarnation or namespace"
    );
    // Generation, region, block, offset, CRC, and all remaining address fields
    // are validated by the addressed store, never inferred from the parent.
    // Shared pages may belong to older generations than their parent.
    Ok(())
}

impl Node {
    fn decode(bytes: Vec<u8>) -> Result<Self> {
        ensure!(
            (HEADER + CRC..=LEAF_MAX).contains(&bytes.len()) && is_page(&bytes),
            "invalid radix page framing"
        );
        let end = bytes.len() - CRC;
        ensure!(
            crc32fast::hash(&bytes[..end]) == u32::from_le_bytes(bytes[end..].try_into().unwrap()),
            "radix page CRC mismatch"
        );
        let level = bytes[4];
        let p = u64_at(&bytes, 8);
        let count = u64_at(&bytes, 16);
        let bitmap = u16::from_le_bytes(bytes[24..26].try_into().unwrap());
        ensure!(
            level <= LEVELS
                && (level == 0) == bytes.starts_with(b"DGL2")
                && bytes[5..8] == [0; 3]
                && bytes[26..32] == [0; 6],
            "invalid radix level, prefix, or padding"
        );
        // A level-zero prefix has 60 bits; the root has none.
        ensure!(
            if level == LEVELS {
                p == 0
            } else {
                p < (1u64 << (60 - 4 * level))
            },
            "noncanonical radix prefix"
        );
        let mut children = [None; 16];
        if level == 0 {
            ensure!(
                count > 0
                    && count == u64::from(bitmap.count_ones())
                    && bytes.len() == HEADER + count as usize * ENTRY_BYTES + CRC,
                "invalid radix leaf coverage"
            );
            let mut ordinal = 0;
            for s in 0..16 {
                if bitmap & (1 << s) == 0 {
                    continue;
                }
                let at = HEADER + ordinal * ENTRY_BYTES;
                let entry = DirectoryEntry::decode(&bytes[at..at + ENTRY_BYTES])?;
                ensure!(
                    entry.source.object >> 4 == p && entry.source.object & 15 == s,
                    "radix leaf entry outside its slot"
                );
                ordinal += 1;
            }
        } else {
            let compact = bytes.starts_with(b"DGI3");
            ensure!(
                if compact {
                    bytes.len() == HEADER + bitmap.count_ones() as usize * LINK_BYTES + CRC
                } else {
                    bitmap == 0 && bytes.len() == INDEX_BYTES
                },
                "invalid radix index framing"
            );
            let mut total = 0u64;
            let mut encoded_slot = 0;
            for (s, child) in children.iter_mut().enumerate() {
                if compact && bitmap & (1 << s) == 0 {
                    continue;
                }
                let at = HEADER + encoded_slot * LINK_BYTES;
                encoded_slot += 1;
                let encoded = &bytes[at..at + GcPageRef::ENCODED_LEN];
                let n = u64_at(&bytes, at + GcPageRef::ENCODED_LEN);
                if n == 0 {
                    ensure!(
                        !compact && encoded.iter().all(|b| *b == 0),
                        "noncanonical empty radix link"
                    );
                } else {
                    // At level 15 a child can contain 2^60 identities. Avoid
                    // computing the root's unrepresentable 2^64 capacity.
                    ensure!(
                        n <= (1u64 << (4 * level)),
                        "radix child count exceeds range"
                    );
                    let reference = GcPageRef::decode(encoded)?;
                    check_reference(reference, level - 1)?;
                    *child = Some(Link {
                        reference,
                        count: n,
                    });
                    total = total.checked_add(n).context("radix count overflow")?;
                }
            }
            ensure!(
                total == count && (count > 0 || (level == LEVELS && p == 0)),
                "radix index count mismatch or unpruned empty branch"
            );
        }
        Ok(Self {
            level,
            prefix: p,
            count,
            bitmap,
            children,
            bytes,
        })
    }

    fn entry(&self, ordinal: usize) -> Result<DirectoryEntry> {
        let at = HEADER + ordinal * ENTRY_BYTES;
        DirectoryEntry::decode(&self.bytes[at..at + ENTRY_BYTES])
    }
}

fn read(store: &mut impl GcPageStore, link: Link, level: u8, p: u64) -> Result<Node> {
    check_reference(link.reference, level)?;
    let bytes = store.read_page(link.reference)?;
    ensure!(
        bytes.len() + FRAME == link.reference.len as usize,
        "radix addressed payload length mismatch"
    );
    let node = Node::decode(bytes)?;
    ensure!(
        node.level == level && node.prefix == p && node.count == link.count,
        "radix page level, prefix, or count mismatch"
    );
    for child in node.children.iter().flatten() {
        same_storage(link.reference, child.reference)?;
    }
    Ok(node)
}

fn root_link(root: DirectoryRoot) -> Link {
    Link {
        reference: root.root,
        count: root.count,
    }
}

/// Find the old page at a stable logical position. A missing link proves an
/// empty old range; a missing addressed page is an error, never an empty range.
fn find(
    store: &mut impl GcPageStore,
    root: DirectoryRoot,
    level: u8,
    p: u64,
) -> Result<Option<(Link, Node)>> {
    let key = p << (4 * level);
    let mut link = root_link(root);
    for l in (level..=LEVELS).rev() {
        let node = read(store, link, l, prefix(key, l))?;
        if l == level {
            return Ok(Some((link, node)));
        }
        match node.children[slot(key, l)] {
            Some(child) => link = child,
            None => return Ok(None),
        }
    }
    unreachable!()
}

fn header(level: u8, p: u64, count: u64, bitmap: u16, capacity: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(capacity);
    bytes.extend_from_slice(if level == 0 { b"DGL2" } else { b"DGI3" });
    bytes.extend_from_slice(&[level, 0, 0, 0]);
    bytes.extend_from_slice(&p.to_le_bytes());
    bytes.extend_from_slice(&count.to_le_bytes());
    bytes.extend_from_slice(&bitmap.to_le_bytes());
    bytes.extend_from_slice(&[0; 6]);
    bytes
}

struct IndexFrame {
    prefix: u64,
    children: [Option<Link>; 16],
}

/// One leaf and fifteen frames. Previous-root searches use only fixed-depth
/// scratch. Errors poison the builder, including a lost append acknowledgement.
pub(crate) struct RadixBuilder {
    previous: Option<DirectoryRoot>,
    leaf: Vec<u8>,
    bitmap: u16,
    frames: Vec<IndexFrame>,
    last: Option<u64>,
    count: u64,
    finished: Option<DirectoryRoot>,
    poisoned: bool,
    written: u64,
    reused: u64,
}

impl RadixBuilder {
    pub(crate) fn new(previous: Option<DirectoryRoot>) -> Self {
        Self {
            previous,
            leaf: Vec::new(),
            bitmap: 0,
            frames: Vec::new(),
            last: None,
            count: 0,
            finished: None,
            poisoned: false,
            written: 0,
            reused: 0,
        }
    }

    fn finish_node(
        &mut self,
        store: &mut impl GcPageStore,
        level: u8,
        p: u64,
        count: u64,
        mut bytes: Vec<u8>,
    ) -> Result<Link> {
        let crc = crc32fast::hash(&bytes);
        bytes.extend_from_slice(&crc.to_le_bytes());
        if let Some(previous) = self.previous {
            if let Some((old, node)) = find(store, previous, level, p)? {
                if node.bytes == bytes {
                    self.reused += 1;
                    return Ok(old);
                }
            }
        }
        let reference = store.append_page(&bytes)?;
        check_reference(reference, level)?;
        ensure!(
            reference.len as usize == bytes.len() + FRAME,
            "append returned wrong radix framing length"
        );
        if let Some(previous) = self.previous {
            same_storage(previous.root, reference)?;
        }
        // Validate namespace/incarnation of every newly linked child as well.
        if level > 0 {
            for child in self.frames[(level - 1) as usize].children.iter().flatten() {
                same_storage(reference, child.reference)?;
            }
        }
        self.written += reference.len as u64;
        Ok(Link { reference, count })
    }

    fn add_child(&mut self, level: u8, child_prefix: u64, child: Link) -> Result<()> {
        let frame = &mut self.frames[(level - 1) as usize];
        ensure!(
            frame.prefix == child_prefix >> 4,
            "radix builder frame prefix mismatch"
        );
        let at = (child_prefix & 15) as usize;
        ensure!(
            frame.children[at].is_none(),
            "duplicate radix builder child"
        );
        frame.children[at] = Some(child);
        Ok(())
    }

    fn close_leaf(&mut self, store: &mut impl GcPageStore) -> Result<()> {
        let p = self.last.context("missing radix leaf identity")? >> 4;
        let count = u64::from(self.bitmap.count_ones());
        let mut bytes = header(0, p, count, self.bitmap, LEAF_MAX);
        bytes.extend_from_slice(&self.leaf);
        let link = self.finish_node(store, 0, p, count, bytes)?;
        self.add_child(1, p, link)?;
        self.leaf.clear();
        self.bitmap = 0;
        Ok(())
    }

    fn close_index(&mut self, store: &mut impl GcPageStore, level: u8) -> Result<Link> {
        let frame = &self.frames[(level - 1) as usize];
        let p = frame.prefix;
        let mut count = 0u64;
        let mut bitmap = 0u16;
        for (s, child) in frame.children.iter().enumerate() {
            if let Some(child) = child {
                bitmap |= 1 << s;
                count = count
                    .checked_add(child.count)
                    .context("radix count overflow")?;
            }
        }
        let mut bytes = header(level, p, count, bitmap, INDEX_BYTES);
        for child in frame.children.into_iter().flatten() {
            bytes.extend_from_slice(&child.reference.encode());
            bytes.extend_from_slice(&child.count.to_le_bytes());
        }
        let link = self.finish_node(store, level, p, count, bytes)?;
        self.frames[(level - 1) as usize].children = [None; 16];
        if level < LEVELS {
            self.add_child(level + 1, p, link)?;
        }
        Ok(link)
    }

    pub(crate) fn push(
        &mut self,
        store: &mut impl GcPageStore,
        entry: DirectoryEntry,
    ) -> Result<()> {
        ensure!(
            !self.poisoned && self.finished.is_none(),
            "radix builder sealed or poisoned"
        );
        let result = (|| {
            let id = entry.source.object;
            ensure!(
                self.last.is_none_or(|last| last < id),
                "radix entries must have strictly increasing unique IDs"
            );
            let encoded = entry.encode()?;
            let key = id >> 4;
            if self.frames.is_empty() {
                self.frames = Vec::with_capacity(LEVELS as usize);
                for l in 1..=LEVELS {
                    self.frames.push(IndexFrame {
                        prefix: prefix(key, l),
                        children: [None; 16],
                    });
                }
                self.leaf = Vec::with_capacity(16 * ENTRY_BYTES);
            }
            if self.last.is_some_and(|last| last >> 4 != key) {
                self.close_leaf(store)?;
                for l in 1..=LEVELS {
                    if self.frames[(l - 1) as usize].prefix == prefix(key, l) {
                        break;
                    }
                    self.close_index(store, l)?;
                    self.frames[(l - 1) as usize].prefix = prefix(key, l);
                }
            }
            self.leaf.extend_from_slice(&encoded);
            self.bitmap |= 1 << (id & 15);
            self.last = Some(id);
            self.count = self.count.checked_add(1).context("radix count overflow")?;
            Ok(())
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    pub(crate) fn finish(&mut self, store: &mut impl GcPageStore) -> Result<DirectoryRoot> {
        ensure!(!self.poisoned, "radix builder poisoned");
        if let Some(root) = self.finished {
            return Ok(root);
        }
        let result = (|| {
            if self.frames.is_empty() {
                self.frames = Vec::with_capacity(LEVELS as usize);
                for _ in 1..=LEVELS {
                    self.frames.push(IndexFrame {
                        prefix: 0,
                        children: [None; 16],
                    });
                }
            }
            if self.last.is_some() {
                self.close_leaf(store)?;
            }
            let mut link = None;
            for l in 1..=LEVELS {
                if self.last.is_some() || l == LEVELS {
                    link = Some(self.close_index(store, l)?);
                }
            }
            let link = link.unwrap();
            ensure!(
                link.count == self.count,
                "radix builder root count mismatch"
            );
            let root = DirectoryRoot {
                root: link.reference,
                count: link.count,
            };
            self.finished = Some(root);
            Ok(root)
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    pub(crate) fn release_buffers(&mut self) -> Result<()> {
        ensure!(
            self.finished.is_some() && !self.poisoned,
            "cannot release unsealed radix builder"
        );
        self.leaf = Vec::new();
        self.frames = Vec::new();
        Ok(())
    }

    pub(crate) fn buffered_bytes(&self) -> usize {
        // Reserve for simultaneous encoded output, decoded comparison node,
        // bounded read buffer, and decoded child links during a descent.
        if self.leaf.capacity() == 0 && self.frames.capacity() == 0 {
            return 0;
        }
        self.leaf.capacity()
            + self.frames.capacity() * core::mem::size_of::<IndexFrame>()
            + 3 * LEAF_MAX
            + 2 * core::mem::size_of::<Node>()
    }
    pub(crate) fn bytes_written(&self) -> u64 {
        self.written
    }
    pub(crate) fn reused_pages(&self) -> u64 {
        self.reused
    }
}

/// Checks root framing, count, and immediate links in exactly one addressed read.
/// This is safe to repeat per lookup or cursor step. Before granting authority,
/// the caller must complete an ordinal traversal: each descent checks the counts
/// and prefixes on its path, and together the ordinals visit every nonempty child.
pub(crate) fn validate(store: &mut impl GcPageStore, root: DirectoryRoot) -> Result<()> {
    read(store, root_link(root), LEVELS, 0)?;
    Ok(())
}

pub(crate) fn entry_at(
    store: &mut impl GcPageStore,
    root: DirectoryRoot,
    mut ordinal: u64,
) -> Result<Option<DirectoryEntry>> {
    let mut link = root_link(root);
    let mut p = 0;
    for level in (0..=LEVELS).rev() {
        let node = read(store, link, level, p)?;
        if ordinal >= node.count {
            return Ok(None);
        }
        if level == 0 {
            return Ok(Some(node.entry(ordinal as usize)?));
        }
        let mut chosen = None;
        for (s, child) in node.children.into_iter().enumerate() {
            if let Some(child) = child {
                if ordinal < child.count {
                    chosen = Some((s, child));
                    break;
                }
                ordinal -= child.count;
            }
        }
        let (s, child) = chosen.context("radix ordinal not covered")?;
        p = (p << 4) | s as u64;
        link = child;
    }
    unreachable!()
}

pub(crate) fn get_raw(
    store: &mut impl GcPageStore,
    root: DirectoryRoot,
    id: u64,
) -> Result<Option<DirectoryEntry>> {
    let key = id >> 4;
    let mut link = root_link(root);
    for level in (0..=LEVELS).rev() {
        let node = read(store, link, level, prefix(key, level))?;
        if level == 0 {
            let s = (id & 15) as u32;
            if node.bitmap & (1 << s) == 0 {
                return Ok(None);
            }
            let ordinal = (node.bitmap & ((1u16 << s) - 1)).count_ones();
            return Ok(Some(node.entry(ordinal as usize)?));
        }
        match node.children[slot(key, level)] {
            Some(child) => link = child,
            None => return Ok(None),
        }
    }
    unreachable!()
}

pub(crate) fn next_raw(
    store: &mut impl GcPageStore,
    root: DirectoryRoot,
    after: Option<u64>,
) -> Result<Option<DirectoryEntry>> {
    fn seek(
        store: &mut impl GcPageStore,
        link: Link,
        level: u8,
        p: u64,
        after: Option<u64>,
    ) -> Result<Option<DirectoryEntry>> {
        let node = read(store, link, level, p)?;
        if level == 0 {
            for ordinal in 0..node.count as usize {
                let entry = node.entry(ordinal)?;
                if after.is_none_or(|id| entry.source.object > id) {
                    return Ok(Some(entry));
                }
            }
        } else {
            for (s, child) in node.children.into_iter().enumerate() {
                let Some(child) = child else {
                    continue;
                };
                let child_prefix = (p << 4) | s as u64;
                // Last ID in this child's range, without shifting by 64.
                let shift = 4 * level;
                let last = (child_prefix << shift) | ((1u64 << shift) - 1);
                if after.is_some_and(|id| last <= id) {
                    continue;
                }
                if let Some(entry) = seek(store, child, level - 1, child_prefix, after)? {
                    return Ok(Some(entry));
                }
            }
        }
        Ok(None)
    }
    seek(store, root_link(root), LEVELS, 0, after)
}

/// Exact physical membership. Unknown formats are retained conservatively;
/// known positional pages cannot be children of this tree.
pub(crate) fn contains_page_ref(
    store: &mut impl GcPageStore,
    root: DirectoryRoot,
    candidate: GcPageRef,
) -> Result<bool> {
    // Validate the current root even for an unrelated candidate.
    read(store, root_link(root), LEVELS, 0)?;
    // Include the largest known legacy context page (64 addressed links).
    // Larger unknown candidates are retained without forcing a backend read.
    const MAX_CANDIDATE: usize = 32 + 64 * GcPageRef::ENCODED_LEN + 8 + FRAME;
    if candidate.kind != 0 || candidate.len as usize > MAX_CANDIDATE {
        return Ok(true);
    }
    candidate.validate()?;
    let bytes = store.read_page(candidate)?;
    if super::super::context::is_context_page(&bytes) {
        return Ok(false);
    }
    if !is_page(&bytes) {
        return Ok(true);
    }
    let node = Node::decode(bytes)?;
    check_reference(candidate, node.level)?;
    ensure!(
        node.bytes.len() + FRAME == candidate.len as usize,
        "radix candidate addressed length mismatch"
    );
    Ok(find(store, root, node.level, node.prefix)?
        .is_some_and(|(link, _)| link.reference == candidate))
}

#[cfg(test)]
mod tests;
