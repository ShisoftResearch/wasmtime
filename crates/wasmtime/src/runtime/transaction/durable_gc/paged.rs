//! Sparse, immutable GC progress with growable working metadata by default.
//!
//! A leaf covers 256 identities, including zero and `u64::MAX`. Fourteen
//! sixteen-way index levels cover the remaining 56 bits. Null links mean known
//! empty coverage; a referenced but unreadable page is always an error. Pending
//! summaries let tracing find work without enumerating all mark pages.
//!
//! Publication freezes the overlay, copies only dirty leaves and their ancestor
//! paths, and finally commits one PGC1 manifest. Unchanged subtrees are shared.
//! No staged page grants reclamation authority. Source data and layouts must
//! remain immutable and retained for `view` until the caller ends this cycle.

use super::page_store::{GcPageRef, GcPageStore, MAX_GC_PAGE_BYTES};
use super::{GcError, GcGraph, GcPhase, GcView, ReadBudget, ScanRead, SliceBudget, SliceReport};
use crate::{Result, ensure};
use alloc::vec::Vec;
use core::{fmt, mem};

const WIDTH: usize = 256;
const LEVELS: usize = 14;
const MAX_KEY: u64 = u64::MAX >> 8;
const SEEN: u8 = 1;
const DONE: u8 = 2;
const ROOT: u8 = 4;
const LINK_BYTES: usize = 2 + GcPageRef::ENCODED_LEN + 16;
const FRAME_BYTES: usize = 44;
/// Maximum opaque runtime provenance/root/stream-cut descriptor.
pub const MAX_CONTEXT_BYTES: usize = 4096;
/// Every individual append, including a maximum-size manifest, fits this bound.
pub const MIN_FLUSH_BYTES: usize = 8192;

/// Optional experimental RAM limit and cumulative graph work between commits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PagedGcConfig {
    /// No RAM cap by default. An explicit experimental limit needs at least
    /// two leaves: a source and a newly discovered child may differ.
    pub max_dirty_pages: Option<usize>,
    /// Counts all graph work, including scans of scalar spans and aliases.
    pub max_batch_work: u64,
}

impl Default for PagedGcConfig {
    fn default() -> Self {
        Self {
            max_dirty_pages: None,
            max_batch_work: 4096,
        }
    }
}

impl PagedGcConfig {
    pub fn minimum_cache_bytes() -> usize {
        Self::fixed_bytes() + 2 * mem::size_of::<Leaf>()
    }
    /// Translate a total collector-owned metadata budget, including fixed index
    /// traversal/checkpoint scratch and two source/target leaves. Graph adapter
    /// caches and backend buffers require their own separate caller budgets.
    pub fn from_cache_bytes(bytes: usize, max_batch_work: u64) -> Result<Self> {
        let fixed = Self::fixed_bytes();
        ensure!(
            bytes >= fixed + 2 * mem::size_of::<Leaf>(),
            "GC cache cannot reserve source, target, and index paths"
        );
        Self {
            max_dirty_pages: Some((bytes - fixed) / mem::size_of::<Leaf>()),
            max_batch_work,
        }
        .validate()
    }
    fn fixed_bytes() -> usize {
        mem::size_of::<PagedDurableGc>()
            + LEVELS * mem::size_of::<Index>()
            + 2 * mem::size_of::<Leaf>()
            + 2 * MAX_GC_PAGE_BYTES
            + 4 * MAX_CONTEXT_BYTES
    }
    fn validate(self) -> Result<Self> {
        ensure!(
            self.max_batch_work > 0,
            "paged GC requires nonzero work budget"
        );
        if let Some(pages) = self.max_dirty_pages {
            ensure!(
                pages >= 2
                    && core::alloc::Layout::array::<Leaf>(pages).is_ok()
                    && pages
                        .checked_mul(mem::size_of::<Leaf>())
                        .and_then(|bytes| bytes.checked_add(Self::fixed_bytes()))
                        .is_some(),
                "paged GC requires at least two representable dirty leaves"
            );
        }
        Ok(self)
    }
    fn dirty_buffer(self) -> Vec<Leaf> {
        match self.max_dirty_pages {
            Some(pages) => Vec::with_capacity(pages),
            None => Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Entry {
    flags: u8,
    cursor: u64,
}
impl Entry {
    fn seen(self) -> bool {
        self.flags & SEEN != 0
    }
    fn pending(self) -> bool {
        self.seen() && self.flags & DONE == 0
    }
}

#[derive(Clone, Debug)]
struct Leaf {
    key: u64,
    entries: [Entry; WIDTH],
}
impl Leaf {
    fn empty(key: u64) -> Self {
        Self {
            key,
            entries: [Entry::default(); WIDTH],
        }
    }
    fn pending(&self) -> bool {
        self.entries.iter().any(|e| e.pending())
    }
    fn counts(&self) -> (u64, u64) {
        (
            self.entries.iter().filter(|e| e.seen()).count() as u64,
            self.entries.iter().filter(|e| e.pending()).count() as u64,
        )
    }
    fn first(&self, offset: usize, pending: bool) -> Option<u64> {
        self.entries
            .iter()
            .enumerate()
            .skip(offset)
            .find(|(_, e)| if pending { e.pending() } else { e.seen() })
            .map(|(slot, _)| (self.key << 8) | slot as u64)
    }
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + 8 + WIDTH * 9 + 8);
        out.extend_from_slice(b"GPL1");
        put(&mut out, self.key);
        for e in &self.entries {
            out.push(e.flags);
            put(&mut out, e.cursor);
        }
        seal(out)
    }
    fn decode(bytes: &[u8], key: u64) -> Result<Self> {
        let mut r = Reader::new(bytes, b"GPL1")?;
        ensure!(r.u64()? == key, "GC leaf coverage mismatch");
        let mut leaf = Self::empty(key);
        for e in &mut leaf.entries {
            e.flags = r.byte()?;
            e.cursor = r.u64()?;
            ensure!(
                e.flags & !7 == 0 && (e.seen() || (e.flags == 0 && e.cursor == 0)),
                "invalid GC mark/cursor"
            );
        }
        r.end()?;
        ensure!(
            leaf.entries.iter().any(|e| e.seen()),
            "referenced empty GC leaf"
        );
        Ok(leaf)
    }
}

#[derive(Clone, Copy, Debug)]
struct Link {
    reference: GcPageRef,
    pending: bool,
    live_count: u64,
    pending_count: u64,
}

#[derive(Clone, Debug)]
struct Index {
    level: u8,
    prefix: u64,
    children: [Option<Link>; 16],
}
impl Index {
    fn empty(level: u8, key: u64) -> Self {
        Self {
            level,
            prefix: key >> (4 * (u32::from(level) + 1)),
            children: [None; 16],
        }
    }
    fn pending(&self) -> bool {
        self.children.iter().flatten().any(|c| c.pending)
    }
    fn counts(&self) -> Result<(u64, u64)> {
        self.children
            .iter()
            .flatten()
            .try_fold((0, 0), |(live, pending), c| {
                Ok((add(live, c.live_count)?, add(pending, c.pending_count)?))
            })
    }
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + 9 + 16 * LINK_BYTES + 8);
        out.extend_from_slice(b"GPI1");
        out.push(self.level);
        put(&mut out, self.prefix);
        for link in &self.children {
            put_link(&mut out, *link);
        }
        seal(out)
    }
    fn decode(bytes: &[u8], level: u8, key: u64) -> Result<Self> {
        let mut r = Reader::new(bytes, b"GPI1")?;
        let mut node = Self::empty(level, key);
        ensure!(
            r.byte()? == node.level && r.u64()? == node.prefix,
            "GC index coverage mismatch"
        );
        for c in &mut node.children {
            *c = r.link()?;
        }
        r.end()?;
        ensure!(
            node.children.iter().any(Option::is_some),
            "referenced empty GC index"
        );
        Ok(node)
    }
}

#[derive(Clone, Debug)]
struct Manifest {
    epoch: u64,
    sequence: u64,
    view: GcView,
    allocation_floor: u64,
    phase: GcPhase,
    root_cursor: u64,
    discovered: u64,
    pending: u64,
    work: u64,
    root: Option<Link>,
    context: Vec<u8>,
}
impl Manifest {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(256 + self.context.len());
        out.extend_from_slice(b"PGC1");
        out.push(1);
        out.push(super::phase_byte(self.phase));
        for n in [
            self.epoch,
            self.sequence,
            self.view.generation,
            self.view.publication_cut,
            self.view.birth_frontier,
            self.allocation_floor,
            self.root_cursor,
            self.discovered,
            self.pending,
            self.work,
        ] {
            put(&mut out, n);
        }
        put_link(&mut out, self.root);
        out.extend_from_slice(&(self.context.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.context);
        seal(out)
    }
    fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= MIN_FLUSH_BYTES - FRAME_BYTES,
            "oversized GC manifest"
        );
        let mut r = Reader::new(bytes, b"PGC1")?;
        ensure!(r.byte()? == 1, "unsupported paged GC schema");
        let phase = match r.byte()? {
            0 => GcPhase::Roots,
            1 => GcPhase::Marking,
            3 => GcPhase::Complete,
            _ => crate::bail!("unpublished GC phase"),
        };
        let mut m = Self {
            epoch: r.u64()?,
            sequence: r.u64()?,
            view: GcView {
                generation: r.u64()?,
                publication_cut: r.u64()?,
                birth_frontier: r.u64()?,
            },
            allocation_floor: r.u64()?,
            root_cursor: r.u64()?,
            discovered: r.u64()?,
            pending: r.u64()?,
            work: r.u64()?,
            root: r.link()?,
            context: Vec::new(),
            phase,
        };
        let count = u32::from_le_bytes(r.take(4)?.try_into().unwrap()) as usize;
        ensure!(count <= MAX_CONTEXT_BYTES, "oversized GC runtime context");
        m.context = r.take(count)?.to_vec();
        r.end()?;
        ensure!(
            m.sequence > 0
                && m.pending <= m.discovered
                && m.root.is_some() == (m.discovered > 0)
                && m.root.map_or((0, 0), |c| (c.live_count, c.pending_count))
                    == (m.discovered, m.pending)
                && (m.phase != GcPhase::Complete || m.pending == 0),
            "inconsistent GC manifest"
        );
        Ok(m)
    }
}

#[derive(Debug)]
struct Flush {
    root: Option<Link>,
    leaf: usize,
    path: Vec<Index>,
    child: Option<Link>,
    writing_parents: bool,
}

/// One incremental flush call. Bytes include the backend's 44-byte framing.
#[derive(Clone, Copy, Debug, Default)]
pub struct FlushReport {
    pub bytes_written: usize,
    pub pages_written: usize,
    pub published: Option<GcPageRef>,
    pub done: bool,
}

/// A resumable completed-live scan; no heap-sized iterator or collection exists.
#[derive(Clone, Copy, Debug)]
pub struct LiveCursor {
    next: Option<u64>,
}
impl Default for LiveCursor {
    fn default() -> Self {
        Self { next: Some(0) }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PagedGcReport {
    pub epoch: u64,
    pub sequence: u64,
    pub phase: GcPhase,
    pub durable_phase: Option<GcPhase>,
    pub root_cursor: u64,
    pub discovered: u64,
    pub pending: u64,
    pub work: u64,
    pub buffered_work: u64,
    pub dirty_pages: usize,
    /// Optional configured metadata reservation, including fixed scratch.
    /// None means no configured RAM bound, not zero memory consumption.
    pub cache_bound_bytes: Option<usize>,
    /// Allocated dirty Vec capacity times leaf size ONLY; not total GC peak RAM.
    pub dirty_allocated_bytes: usize,
    pub cache_peak_pages: usize,
    pub requires_replay: bool,
    pub checkpoint_active: bool,
}

/// One fixed-view writer. Errors during append/publication require reopening.
#[derive(Debug)]
pub struct PagedDurableGc {
    config: PagedGcConfig,
    working: Manifest,
    committed: Manifest,
    manifest_ref: Option<GcPageRef>,
    dirty: Vec<Leaf>,
    flush: Option<Flush>,
    changed: bool,
    poisoned: bool,
    peak: usize,
}

impl PagedDurableGc {
    pub fn new(
        epoch: u64,
        view: GcView,
        allocation_floor: u64,
        context: &[u8],
        config: PagedGcConfig,
    ) -> Result<Self> {
        let config = config.validate()?;
        ensure!(context.len() <= MAX_CONTEXT_BYTES, "oversized GC context");
        let m = Manifest {
            epoch,
            sequence: 0,
            view,
            allocation_floor,
            phase: GcPhase::Roots,
            root_cursor: 0,
            discovered: 0,
            pending: 0,
            work: 0,
            root: None,
            context: context.to_vec(),
        };
        Ok(Self {
            config,
            working: m.clone(),
            committed: m,
            manifest_ref: None,
            dirty: config.dirty_buffer(),
            flush: None,
            changed: true,
            poisoned: false,
            peak: 0,
        })
    }
    pub fn begin(
        epoch: u64,
        view: GcView,
        allocation_floor: u64,
        context: &[u8],
        config: PagedGcConfig,
    ) -> Result<Self> {
        Self::new(epoch, view, allocation_floor, context, config)
    }

    /// The caller must select an actually committed manifest, never an append.
    pub fn recover(
        store: &mut impl GcPageStore,
        payload: &[u8],
        config: PagedGcConfig,
    ) -> Result<Self> {
        let config = config.validate()?;
        let m = Manifest::decode(payload)?;
        if let Some(root) = m.root {
            let node = read_index(store, root, 13, 0)?;
            ensure!(node.pending() == root.pending, "GC root summary mismatch");
        }
        Ok(Self {
            config,
            working: m.clone(),
            committed: m,
            manifest_ref: None,
            dirty: config.dirty_buffer(),
            flush: None,
            changed: false,
            poisoned: false,
            peak: 0,
        })
    }
    pub fn recover_ref(
        store: &mut impl GcPageStore,
        reference: GcPageRef,
        config: PagedGcConfig,
    ) -> Result<Self> {
        ensure!(
            reference.kind == 1,
            "GC recovery requires a published manifest"
        );
        let payload = store.read_page(reference)?;
        let mut gc = Self::recover(store, &payload, config)?;
        gc.manifest_ref = Some(reference);
        Ok(gc)
    }
    pub fn epoch(&self) -> u64 {
        self.working.epoch
    }
    pub fn view(&self) -> GcView {
        self.working.view
    }
    pub fn allocation_floor(&self) -> u64 {
        self.working.allocation_floor
    }
    pub fn context(&self) -> &[u8] {
        &self.working.context
    }
    pub fn manifest_ref(&self) -> Option<GcPageRef> {
        self.manifest_ref
    }

    /// Validate every page in the committed mark tree, including non-pending
    /// subtrees of an unfinished trace. Dirty/staged working state is ignored.
    /// This checks storage and component invariants, not native LP commitment
    /// or opaque runtime-context authority; those remain caller obligations.
    /// Traversal uses at most LEVELS index frames and a growing address set.
    pub(crate) fn validate_committed_storage(&self, store: &mut impl GcPageStore) -> Result<()> {
        use alloc::collections::BTreeSet;

        fn claim(
            reference: GcPageRef,
            epoch: u64,
            seen: &mut BTreeSet<(u64, u64, u32, u32, u32)>,
        ) -> Result<()> {
            reference.validate()?;
            ensure!(
                reference.epoch == epoch,
                "foreign epoch in committed GC storage"
            );
            // Ignore mutable descriptor fields (including generation/checksum)
            // in the key: one physical page cannot cover two trie positions.
            ensure!(
                seen.insert((
                    reference.incarnation_high,
                    reference.incarnation_low,
                    reference.region,
                    reference.block,
                    reference.offset
                )),
                "cyclic or reused address in committed GC storage"
            );
            Ok(())
        }
        fn descend(
            store: &mut impl GcPageStore,
            link: Link,
            level: u8,
            base: u64,
            epoch: u64,
            seen: &mut BTreeSet<(u64, u64, u32, u32, u32)>,
        ) -> Result<()> {
            claim(link.reference, epoch, seen)?;
            let node = read_index(store, link, level, base)?;
            for (slot, child) in node.children.iter().enumerate() {
                let Some(child) = child else { continue };
                let key = base | ((slot as u64) << (4 * u32::from(level)));
                if level == 0 {
                    claim(child.reference, epoch, seen)?;
                    read_leaf(store, *child, key)?;
                } else {
                    descend(store, *child, level - 1, key, epoch, seen)?;
                }
            }
            Ok(())
        }

        self.ready()?;
        // Reuse the component's manifest decoder for phase/root/count rules.
        // sequence==0 (a fresh, unpublished collector) is rejected there too.
        let encoded = self.committed.encode();
        let manifest = Manifest::decode(&encoded)?;
        let mut seen = BTreeSet::new();
        if let Some(reference) = self.manifest_ref {
            claim(reference, manifest.epoch, &mut seen)?;
            ensure!(reference.kind == 1, "committed GC handle is not a manifest");
            ensure!(
                store.read_page(reference)? == encoded,
                "committed GC manifest differs from storage"
            );
        }
        if let Some(root) = manifest.root {
            descend(
                store,
                root,
                (LEVELS - 1) as u8,
                0,
                manifest.epoch,
                &mut seen,
            )?;
        }
        Ok(())
    }
    /// Relaxing/removing a RAM limit preserves a dirty overlay without flushing.
    /// Shrinking an allocated buffer requires a clean overlay; reducing the
    /// work limit below buffered work also requires a flush.
    pub fn set_config(&mut self, config: PagedGcConfig) -> Result<()> {
        self.ready()?;
        let config = config.validate()?;
        if self.flush.is_some()
            || self.working.work - self.committed.work > config.max_batch_work
            || config
                .max_dirty_pages
                .is_some_and(|limit| self.dirty.capacity() > limit && !self.dirty.is_empty())
        {
            return Err(crate::Error::new(GcError::NeedsFlush));
        }
        if config.max_dirty_pages != self.config.max_dirty_pages && self.dirty.is_empty() {
            if config.max_dirty_pages.is_some() {
                self.dirty = Vec::new();
                self.dirty = config.dirty_buffer();
            }
        }
        self.config = config;
        Ok(())
    }
    pub fn complete(&self) -> bool {
        !self.poisoned && self.committed.phase == GcPhase::Complete
    }
    pub fn set_context(&mut self, context: &[u8]) -> Result<()> {
        self.ready()?;
        ensure!(
            self.flush.is_none(),
            "GC checkpoint freezes runtime context"
        );
        ensure!(context.len() <= MAX_CONTEXT_BYTES, "oversized GC context");
        if self.working.context != context {
            self.working.context = context.to_vec();
            self.changed = true;
        }
        Ok(())
    }
    pub fn report(&self) -> PagedGcReport {
        PagedGcReport {
            epoch: self.working.epoch,
            sequence: self.committed.sequence,
            phase: self.working.phase,
            durable_phase: if self.manifest_ref.is_some() || self.committed.sequence > 0 {
                Some(self.committed.phase)
            } else {
                None
            },
            root_cursor: self.working.root_cursor,
            discovered: self.working.discovered,
            pending: self.working.pending,
            work: self.working.work,
            buffered_work: self.working.work - self.committed.work,
            dirty_pages: self.dirty.len(),
            cache_peak_pages: self.peak,
            // Config validation checked this arithmetic and allocation layout.
            cache_bound_bytes: self
                .config
                .max_dirty_pages
                .map(|pages| PagedGcConfig::fixed_bytes() + pages * mem::size_of::<Leaf>()),
            // A Vec's allocated element layout is representable by construction.
            dirty_allocated_bytes: self.dirty.capacity() * mem::size_of::<Leaf>(),
            requires_replay: self.poisoned,
            checkpoint_active: self.flush.is_some(),
        }
    }
    pub fn needs_flush(&self) -> bool {
        self.flush.is_some()
            || (self.changed
                && (self
                    .config
                    .max_dirty_pages
                    .is_some_and(|limit| self.dirty.len() >= limit - 1)
                    || self.working.work - self.committed.work >= self.config.max_batch_work
                    || matches!(self.working.phase, GcPhase::Marked | GcPhase::Complete)))
    }
    fn ready(&self) -> Result<()> {
        if self.poisoned {
            return Err(crate::Error::new(GcError::RequiresReplay));
        }
        Ok(())
    }
    fn dirty_slot(&self, key: u64) -> Option<usize> {
        self.dirty.iter().position(|p| p.key == key)
    }
    fn working_leaf(&self, store: &mut impl GcPageStore, key: u64) -> Result<Leaf> {
        if let Some(i) = self.dirty_slot(key) {
            return Ok(self.dirty[i].clone());
        }
        load_leaf(store, self.committed.root, key)
    }
    fn entry(&self, store: &mut impl GcPageStore, id: u64) -> Result<Entry> {
        Ok(self.working_leaf(store, id >> 8)?.entries[id as usize & 255])
    }
    #[cfg(test)]
    pub(crate) fn pending_cursor_for_test(
        &self,
        store: &mut impl GcPageStore,
        id: u64,
    ) -> Result<Option<u64>> {
        let entry = self.entry(store, id)?;
        Ok(entry.pending().then_some(entry.cursor))
    }
    #[cfg(test)]
    pub(crate) fn committed_progress_for_test(&self) -> (GcPhase, u64, u64) {
        (
            self.committed.phase,
            self.committed.work,
            self.committed.pending,
        )
    }
    fn install(&mut self, store: &mut impl GcPageStore, id: u64, entry: Entry) -> Result<()> {
        let key = id >> 8;
        let slot = if let Some(i) = self.dirty_slot(key) {
            i
        } else {
            ensure!(
                self.config
                    .max_dirty_pages
                    .is_none_or(|limit| self.dirty.len() < limit),
                "GC dirty reservation missing"
            );
            let leaf = load_leaf(store, self.committed.root, key)?;
            if let Some(limit) = self.config.max_dirty_pages {
                if self.dirty.len() == self.dirty.capacity() {
                    // A relaxed explicit cap may exceed the old allocation.
                    // Reserve exactly, avoiding geometric growth beyond the cap.
                    self.dirty.reserve_exact(limit - self.dirty.len());
                }
            }
            self.dirty.push(leaf);
            self.dirty.len() - 1
        };
        self.dirty[slot].entries[id as usize & 255] = entry;
        self.peak = self.peak.max(self.dirty.len() + LEVELS + 2);
        self.changed = true;
        Ok(())
    }
    fn discover(&mut self, store: &mut impl GcPageStore, id: u64, root: bool) -> Result<()> {
        let mut e = self.entry(store, id)?;
        if !e.seen() {
            self.working.discovered = add(self.working.discovered, 1)?;
            self.working.pending = add(self.working.pending, 1)?;
        }
        let flags = e.flags | SEEN | if root { ROOT } else { 0 };
        if e.flags != flags {
            e.flags = flags;
            self.install(store, id, e)?;
        }
        Ok(())
    }

    /// Stage one caller-proven post-E identity in the final Keep union after
    /// the E trace is durably complete. This performs no graph callback and
    /// adds no pending work. Existing cursor/root flags remain unchanged.
    ///
    /// True means already retained or staged; false means NeedsFlush: a new
    /// dirty leaf cannot fit the explicit cap, so the caller keeps the ID and
    /// retries after flushing. This method never publishes. contains_live still
    /// reads the committed tree until flush publishes the overlay.
    ///
    /// complete() alone does not certify F. The caller must keep application
    /// admission and retirement closed until the final context and entire Keep
    /// union have committed, including across intermediate capacity flushes.
    pub(crate) fn retain_completed(
        &mut self,
        store: &mut impl GcPageStore,
        id: u64,
    ) -> Result<bool> {
        self.ready()?;
        ensure!(
            self.flush.is_none(),
            "GC checkpoint freezes final Keep additions"
        );
        ensure!(
            self.complete() && self.working.phase == GcPhase::Complete && self.working.pending == 0,
            "final Keep requires durably completed tracing"
        );
        let result = (|| {
            let mut entry = self.entry(store, id)?;
            ensure!(
                !entry.pending(),
                "completed GC entry still has pending work"
            );
            if entry.seen() {
                return Ok(true);
            }
            if self.dirty_slot(id >> 8).is_none()
                && self
                    .config
                    .max_dirty_pages
                    .is_some_and(|limit| self.dirty.len() >= limit)
            {
                return Ok(false);
            }
            let discovered = add(self.working.discovered, 1)?;
            entry.flags |= SEEN | DONE;
            self.install(store, id, entry)?;
            self.working.discovered = discovered;
            Ok(true)
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    /// One pending lookup, merging the current dirty overlay overrides.
    pub fn next_pending(&mut self, store: &mut impl GcPageStore) -> Result<Option<u64>> {
        self.ready()?;
        ensure!(self.flush.is_none(), "GC checkpoint freezes pending lookup");
        let local = self.dirty.iter().filter_map(|p| p.first(0, true)).min();
        let mut key = 0;
        let durable = loop {
            let Some((found, link)) = seek(store, self.committed.root, key, true)? else {
                break None;
            };
            if self.dirty_slot(found).is_none() {
                let leaf = read_leaf(store, link, found)?;
                break leaf.first(0, true);
            }
            if found == MAX_KEY {
                break None;
            }
            key = found + 1;
        };
        Ok(match (local, durable) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        })
    }

    pub fn slice<G: GcGraph>(
        &mut self,
        graph: &mut G,
        store: &mut impl GcPageStore,
        budget: SliceBudget,
    ) -> Result<SliceReport>
    where
        G::Error: fmt::Display,
    {
        self.ready()?;
        ensure!(self.flush.is_none(), "GC checkpoint freezes scanning");
        let result = self.slice_inner(graph, store, budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn slice_inner<G: GcGraph>(
        &mut self,
        graph: &mut G,
        store: &mut impl GcPageStore,
        budget: SliceBudget,
    ) -> Result<SliceReport>
    where
        G::Error: fmt::Display,
    {
        let mut used = SliceReport::default();
        while used.edges < budget.edges && used.bytes < budget.bytes && used.work < budget.work {
            if self.working.phase == GcPhase::Marked || self.complete() {
                break;
            }
            let roots = self.working.phase == GcPhase::Roots;
            let source = if roots {
                None
            } else {
                self.next_pending(store)?
            };
            if !roots && source.is_none() {
                ensure!(self.working.pending == 0, "GC pending summary lost work");
                self.working.phase = GcPhase::Marked;
                self.changed = true;
                break;
            }
            // Reserve before the graph callback; never advance a source past a
            // discovery that cannot fit. Index paths live in separate fixed scratch.
            let source_pages =
                usize::from(source.is_some_and(|id| self.dirty_slot(id >> 8).is_none()));
            if self
                .config
                .max_dirty_pages
                .is_some_and(|limit| self.dirty.len() + source_pages + 1 > limit)
            {
                break;
            }
            let remaining = self.config.max_batch_work - (self.working.work - self.committed.work);
            if remaining == 0 {
                break;
            }
            let rb = ReadBudget {
                bytes: budget.bytes - used.bytes,
                work: (budget.work - used.work).min(remaining),
            };
            let previous = match source {
                Some(id) => self.entry(store, id)?.cursor,
                None => self.working.root_cursor,
            };
            let read = match source {
                Some(id) => graph.edge_at(self.working.view, id, previous, rb),
                None => graph.root_at(self.working.view, previous, rb),
            }
            .map_err(|e| crate::format_err!("paged GC graph: {e}"))?;
            let (bytes, work) = match read {
                ScanRead::Yield => {
                    used.read_yielded = true;
                    break;
                }
                ScanRead::Item {
                    bytes,
                    work,
                    next_cursor,
                    ..
                } => {
                    ensure!(next_cursor > previous, "GC graph cursor did not advance");
                    (bytes, work)
                }
                ScanRead::End { bytes, work } => (bytes, work),
            };
            ensure!(
                bytes <= rb.bytes && work > 0 && work <= rb.work,
                "GC graph exceeded budget"
            );
            match read {
                ScanRead::Item {
                    target,
                    next_cursor,
                    ..
                } => {
                    if let Some(id) = target {
                        self.discover(store, id, roots)?;
                    }
                    if let Some(id) = source {
                        let mut e = self.entry(store, id)?;
                        e.cursor = next_cursor;
                        self.install(store, id, e)?;
                    } else {
                        self.working.root_cursor = next_cursor;
                    }
                }
                ScanRead::End { .. } => {
                    if let Some(id) = source {
                        let mut e = self.entry(store, id)?;
                        e.flags |= DONE;
                        self.install(store, id, e)?;
                        self.working.pending -= 1;
                    } else {
                        self.working.phase = GcPhase::Marking;
                    }
                }
                ScanRead::Yield => unreachable!(),
            }
            self.working.work = add(self.working.work, work)?;
            #[cfg(test)]
            crate::runtime::transaction::trace_measurement::record(
                self.working.epoch,
                self.working.view,
                self.working.work,
                work,
                bytes,
                source.is_none(),
            );
            self.changed = true;
            used.edges += 1;
            used.bytes += bytes;
            used.work += work;
        }
        Ok(used)
    }

    /// Each call writes at most max_bytes, including framing. Intermediate
    /// references are retained in fixed-depth checkpoint state, never evicted.
    pub fn flush_step(
        &mut self,
        store: &mut impl GcPageStore,
        max_bytes: usize,
    ) -> Result<FlushReport> {
        self.ready()?;
        ensure!(
            max_bytes >= MIN_FLUSH_BYTES,
            "paged GC flush budget must be at least {MIN_FLUSH_BYTES}"
        );
        if !self.changed && self.flush.is_none() {
            return Ok(FlushReport {
                done: true,
                ..Default::default()
            });
        }
        let mut flush = self.flush.take().unwrap_or_else(|| Flush {
            root: self.committed.root,
            leaf: 0,
            path: Vec::with_capacity(LEVELS),
            child: None,
            writing_parents: false,
        });
        let result = self.flush_inner(store, max_bytes, &mut flush);
        match result {
            Ok(report) => {
                if !report.done {
                    self.flush = Some(flush);
                }
                Ok(report)
            }
            Err(e) => {
                self.poisoned = true;
                Err(e)
            }
        }
    }
    fn flush_inner(
        &mut self,
        store: &mut impl GcPageStore,
        max_bytes: usize,
        f: &mut Flush,
    ) -> Result<FlushReport> {
        let mut report = FlushReport::default();
        loop {
            if f.leaf == self.dirty.len() {
                let mut manifest = self.working.clone();
                manifest.root = f.root;
                manifest.sequence = add(self.committed.sequence, 1)?;
                if manifest.phase == GcPhase::Marked {
                    manifest.phase = GcPhase::Complete;
                }
                ensure!(
                    manifest
                        .root
                        .map_or((0, 0), |c| (c.live_count, c.pending_count))
                        == (manifest.discovered, manifest.pending),
                    "GC pending tree disagrees with manifest"
                );
                let bytes = manifest.encode();
                if bytes.len() + FRAME_BYTES > max_bytes - report.bytes_written {
                    break;
                }
                let reference = store.publish(&bytes)?;
                validate_written(reference, bytes.len(), 1)?;
                report.bytes_written += reference.len as usize;
                report.published = Some(reference);
                report.done = true;
                self.committed = manifest.clone();
                self.working = manifest;
                self.manifest_ref = Some(reference);
                self.dirty.clear();
                self.changed = false;
                return Ok(report);
            }
            let key = self.dirty[f.leaf].key;
            if !f.writing_parents {
                if f.path.is_empty() {
                    let mut link = f.root;
                    for level in (0..LEVELS as u8).rev() {
                        let node = match link {
                            Some(c) => read_index(store, c, level, key)?,
                            None => Index::empty(level, key),
                        };
                        link = node.children[nibble(key, level)];
                        f.path.push(node);
                    }
                }
                let bytes = self.dirty[f.leaf].encode();
                if bytes.len() + FRAME_BYTES > max_bytes - report.bytes_written {
                    break;
                }
                let reference = store.append_page(&bytes)?;
                validate_written(reference, bytes.len(), 0)?;
                report.bytes_written += reference.len as usize;
                report.pages_written += 1;
                let (live_count, pending_count) = self.dirty[f.leaf].counts();
                f.child = Some(Link {
                    reference,
                    pending: pending_count > 0,
                    live_count,
                    pending_count,
                });
                f.writing_parents = true;
            } else {
                let node = f.path.last_mut().expect("parent stack");
                node.children[nibble(key, node.level)] = f.child;
                let bytes = node.encode();
                if bytes.len() + FRAME_BYTES > max_bytes - report.bytes_written {
                    break;
                }
                let reference = store.append_page(&bytes)?;
                validate_written(reference, bytes.len(), 0)?;
                report.bytes_written += reference.len as usize;
                report.pages_written += 1;
                let (live_count, pending_count) = node.counts()?;
                f.child = Some(Link {
                    reference,
                    pending: pending_count > 0,
                    live_count,
                    pending_count,
                });
                f.path.pop();
                if f.path.is_empty() {
                    f.root = f.child;
                    f.leaf += 1;
                    f.writing_parents = false;
                }
            }
        }
        Ok(report)
    }

    /// False is reclamation evidence only after completed durable publication.
    pub fn contains_live(&self, store: &mut impl GcPageStore, id: u64) -> Result<bool> {
        self.ready()?;
        ensure!(
            self.complete(),
            "partial GC marks are not liveness evidence"
        );
        Ok(load_leaf(store, self.committed.root, id >> 8)?.entries[id as usize & 255].seen())
    }

    /// Check a physical metadata dependency without collecting the closure.
    /// GPL1/GPI1 encode their logical position, so an addressed candidate and at
    /// most fourteen indexes plus one leaf suffice. Shared unchanged references
    /// compare equal; replaced paths do not. Unknown opaque runtime formats are
    /// conservatively retained and require the runtime's separate lookup.
    ///
    /// Requiring completed liveness prevents a new partial epoch from discarding
    /// the previous completed proof. The caller also pins runtime-context trees
    /// and source data, excludes a competing writer, and keeps the manifest cut
    /// fixed throughout a physical retirement pass.
    pub fn contains_page_ref(
        &self,
        store: &mut impl GcPageStore,
        candidate: GcPageRef,
    ) -> Result<bool> {
        self.ready()?;
        ensure!(
            self.complete() && !self.changed && self.flush.is_none() && self.manifest_ref.is_some(),
            "GC history retirement requires stable completed liveness and a manifest handle"
        );
        if self.manifest_ref == Some(candidate) {
            return Ok(true);
        }
        if candidate.kind == 1 {
            return Ok(false);
        }
        let bytes = store.read_page(candidate)?;
        let (key, target_level) = if bytes.starts_with(b"GPL1") {
            let mut reader = Reader::new(&bytes, b"GPL1")?;
            let key = reader.u64()?;
            ensure!(key <= MAX_KEY, "invalid GC leaf key");
            Leaf::decode(&bytes, key)?;
            (key, None)
        } else if bytes.starts_with(b"GPI1") {
            let mut reader = Reader::new(&bytes, b"GPI1")?;
            let level = reader.byte()?;
            let prefix = reader.u64()?;
            ensure!(usize::from(level) < LEVELS, "invalid GC index level");
            let shift = 4 * (u32::from(level) + 1);
            ensure!(prefix <= MAX_KEY >> shift, "invalid GC index prefix");
            let key = prefix << shift;
            Index::decode(&bytes, level, key)?.counts()?;
            (key, Some(level))
        } else {
            return Ok(true);
        };
        let mut link = self.committed.root;
        for level in (0..LEVELS as u8).rev() {
            let Some(current) = link else {
                return Ok(false);
            };
            let node = read_index(store, current, level, key)?;
            if target_level == Some(level) {
                return Ok(current.reference == candidate);
            }
            link = node.children[nibble(key, level)];
        }
        match link {
            Some(current) => {
                read_leaf(store, current, key)?;
                Ok(current.reference == candidate)
            }
            None => Ok(false),
        }
    }
    /// A single bounded radix successor lookup, not a collected live-ID set.
    pub fn next_live(
        &self,
        store: &mut impl GcPageStore,
        cursor: &mut LiveCursor,
    ) -> Result<Option<u64>> {
        self.ready()?;
        ensure!(
            self.complete(),
            "partial GC marks are not liveness evidence"
        );
        let Some(start) = cursor.next else {
            return Ok(None);
        };
        let mut key = start >> 8;
        loop {
            let Some((found, link)) = seek(store, self.committed.root, key, false)? else {
                cursor.next = None;
                return Ok(None);
            };
            let leaf = read_leaf(store, link, found)?;
            let offset = if found == start >> 8 {
                start as usize & 255
            } else {
                0
            };
            if let Some(id) = leaf.first(offset, false) {
                cursor.next = id.checked_add(1);
                return Ok(Some(id));
            }
            if found == MAX_KEY {
                cursor.next = None;
                return Ok(None);
            }
            key = found + 1;
        }
    }
}

fn nibble(key: u64, level: u8) -> usize {
    ((key >> (4 * u32::from(level))) & 15) as usize
}
fn read_index(store: &mut impl GcPageStore, link: Link, level: u8, key: u64) -> Result<Index> {
    ensure!(link.reference.kind == 0, "manifest used as GC index");
    let bytes = store.read_page(link.reference)?;
    let node = Index::decode(&bytes, level, key)?;
    ensure!(
        node.pending() == link.pending && node.counts()? == (link.live_count, link.pending_count),
        "GC index summary/count mismatch"
    );
    Ok(node)
}
fn read_leaf(store: &mut impl GcPageStore, link: Link, key: u64) -> Result<Leaf> {
    ensure!(link.reference.kind == 0, "manifest used as GC leaf");
    let bytes = store.read_page(link.reference)?;
    let leaf = Leaf::decode(&bytes, key)?;
    ensure!(
        leaf.pending() == link.pending && leaf.counts() == (link.live_count, link.pending_count),
        "GC leaf summary/count mismatch"
    );
    Ok(leaf)
}
fn load_leaf(store: &mut impl GcPageStore, mut link: Option<Link>, key: u64) -> Result<Leaf> {
    for level in (0..LEVELS as u8).rev() {
        let Some(child) = link else {
            return Ok(Leaf::empty(key));
        };
        link = read_index(store, child, level, key)?.children[nibble(key, level)];
    }
    match link {
        Some(c) => read_leaf(store, c, key),
        None => Ok(Leaf::empty(key)),
    }
}

/// Recursion depth is exactly bounded by LEVELS; summaries skip whole subtrees.
fn seek(
    store: &mut impl GcPageStore,
    root: Option<Link>,
    minimum: u64,
    pending: bool,
) -> Result<Option<(u64, Link)>> {
    fn descend(
        store: &mut impl GcPageStore,
        link: Link,
        level: u8,
        base: u64,
        minimum: u64,
        pending: bool,
    ) -> Result<Option<(u64, Link)>> {
        if pending && !link.pending {
            return Ok(None);
        }
        let node = read_index(store, link, level, base)?;
        for (slot, child) in node.children.iter().enumerate() {
            let low = base | ((slot as u64) << (4 * u32::from(level)));
            let high = low | ((1u64 << (4 * u32::from(level))) - 1);
            if high < minimum {
                continue;
            }
            let Some(child) = child else {
                continue;
            };
            if pending && !child.pending {
                continue;
            }
            if level == 0 {
                return Ok(Some((low, *child)));
            }
            if let Some(found) = descend(store, *child, level - 1, low, minimum, pending)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }
    match root {
        Some(c) => descend(store, c, 13, 0, minimum, pending),
        None => Ok(None),
    }
}

fn add(n: u64, delta: u64) -> Result<u64> {
    n.checked_add(delta)
        .ok_or_else(|| crate::Error::new(GcError::Overflow))
}
fn validate_written(reference: GcPageRef, size: usize, kind: u32) -> Result<()> {
    reference.validate()?;
    ensure!(
        reference.kind == kind && reference.len as usize == size + FRAME_BYTES,
        "GC page store returned an inconsistent address"
    );
    Ok(())
}
fn put(out: &mut Vec<u8>, n: u64) {
    out.extend_from_slice(&n.to_le_bytes());
}
fn put_link(out: &mut Vec<u8>, link: Option<Link>) {
    out.push(u8::from(link.is_some()));
    out.push(u8::from(link.is_some_and(|c| c.pending)));
    out.extend_from_slice(&link.map_or([0; GcPageRef::ENCODED_LEN], |c| c.reference.encode()));
    put(out, link.map_or(0, |c| c.live_count));
    put(out, link.map_or(0, |c| c.pending_count));
}
fn seal(mut out: Vec<u8>) -> Vec<u8> {
    let sum = super::checksum(&out);
    put(&mut out, sum);
    out
}
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8], magic: &[u8; 4]) -> Result<Self> {
        ensure!(
            bytes.len() >= 12 && bytes.len() <= MAX_GC_PAGE_BYTES && &bytes[..4] == magic,
            "invalid GC page framing"
        );
        let end = bytes.len() - 8;
        ensure!(
            super::checksum(&bytes[..end]) == u64::from_le_bytes(bytes[end..].try_into().unwrap()),
            "GC metadata checksum mismatch"
        );
        Ok(Self {
            bytes: &bytes[..end],
            at: 4,
        })
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        ensure!(
            n <= self.bytes.len().saturating_sub(self.at),
            "truncated GC page"
        );
        let part = &self.bytes[self.at..self.at + n];
        self.at += n;
        Ok(part)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn link(&mut self) -> Result<Option<Link>> {
        let present = self.byte()?;
        let pending = self.byte()?;
        let bytes = self.take(GcPageRef::ENCODED_LEN)?;
        let live_count = self.u64()?;
        let pending_count = self.u64()?;
        ensure!(present <= 1 && pending <= 1, "invalid GC link flags");
        if present == 0 {
            ensure!(
                pending == 0
                    && live_count == 0
                    && pending_count == 0
                    && bytes.iter().all(|b| *b == 0),
                "invalid empty GC coverage"
            );
            Ok(None)
        } else {
            let reference = GcPageRef::decode(bytes)?;
            ensure!(reference.kind == 0, "manifest in GC metadata tree");
            ensure!(
                live_count > 0
                    && pending_count <= live_count
                    && (pending != 0) == (pending_count > 0),
                "invalid GC subtree counts"
            );
            Ok(Some(Link {
                reference,
                pending: pending != 0,
                live_count,
                pending_count,
            }))
        }
    }
    fn end(self) -> Result<()> {
        ensure!(self.at == self.bytes.len(), "trailing GC metadata");
        Ok(())
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "paged/final_keep_tests.rs"]
mod final_keep_tests;

#[cfg(test)]
#[path = "paged/validation_tests.rs"]
mod validation_tests;
