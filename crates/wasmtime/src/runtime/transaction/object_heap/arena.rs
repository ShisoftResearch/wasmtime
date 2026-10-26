//! Pure-volatile, line-granular buddy spans. Bodies live in independently owned
//! fixed chunks: growth never copies old bodies. One indexed node per admitted
//! line supports intrusive free lists and bounded buddy coalescing. A history
//! bitmap measures reuse of line capacity (including padding), not device writes.
//!
//! All allocation/free work is planned before mutation. Metadata work counts
//! order lookups, splits/coalesces, free-list head/node touches and bitmap-word
//! touches. Byte work counts admitted body zeroing, metadata initialization/copy,
//! allocation span zeroing and encoded-body copy. Neither limit restricts reads.

use super::{BLOCK_SIZE, IMMIX_LINE_SIZE, ObjectRecordLocation};
use crate::prelude::*;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::mem::size_of;
use core::sync::atomic::{AtomicU64, Ordering};

static NEXT_ARENA_ID: AtomicU64 = AtomicU64::new(1);

const NONE: u32 = u32::MAX;
const ORDERS: usize = 32;
const EMPTY: u8 = 0;
const FREE: u8 = 1;
const USED: u8 = 2;

#[derive(Clone, Copy, Debug)]
pub(super) struct Policy {
    pub raw_bytes: usize,
    pub metadata_bytes: usize,
    pub work: usize,
    pub admission_bytes: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Allocation {
    owner: u64,
    line: u32,
    order: u8,
    token: u64,
    len: usize,
}

#[derive(Clone, Copy, Debug)]
struct Node {
    next: u32,
    prev: u32,
    token: u64,
    len: usize,
    order: u8,
    state: u8,
}

impl Node {
    const EMPTY: Self = Self {
        next: NONE,
        prev: NONE,
        token: 0,
        len: 0,
        order: 0,
        state: EMPTY,
    };
}

#[derive(Debug)]
struct Chunk {
    base: u32,
    order: u8,
    bytes: Box<[u8]>,
    history: Box<[u64]>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Work {
    orders: usize,
    splits: usize,
    coalesces: usize,
    probes: usize,
    history: usize,
    admitted_zero: usize,
    metadata_written: usize,
    allocation_zero: usize,
    copied: usize,
}

impl Work {
    fn steps(self) -> usize {
        self.orders + self.splits + self.coalesces + self.probes + self.history
    }
    fn bytes(self) -> Result<usize> {
        self.admitted_zero
            .checked_add(self.metadata_written)
            .and_then(|n| n.checked_add(self.allocation_zero))
            .and_then(|n| n.checked_add(self.copied))
            .context("arena byte work overflow")
    }
    fn check(self, policy: Policy) -> Result<()> {
        ensure!(
            self.steps() <= policy.work,
            "volatile arena metadata work budget exhausted"
        );
        ensure!(
            self.bytes()? <= policy.admission_bytes,
            "volatile arena allocation/admission byte work budget exhausted"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Counters {
    pub reused_line_bytes: u64,
    pub freed_span_bytes: u64,
    pub splits: u64,
    pub coalesces: u64,
    pub free_list_probes: u64,
    pub order_probes: u64,
    pub history_word_touches: u64,
    pub admitted_zeroed_bytes: u64,
    pub allocation_zeroed_bytes: u64,
    pub payload_copied_bytes: u64,
    pub metadata_written_bytes: u64,
    pub max_steps: usize,
    pub max_byte_work: usize,
    pub metadata_overlap_peak_bytes: usize,
    pub admission_transient_peak_bytes: usize,
}

impl Counters {
    fn after(mut self, work: Work, reused: usize, freed: usize) -> Result<Self> {
        macro_rules! add {
            ($field:ident, $value:expr) => {
                self.$field = self
                    .$field
                    .checked_add(u64::try_from($value)?)
                    .context("arena counter exhausted")?;
            };
        }
        add!(reused_line_bytes, reused);
        add!(freed_span_bytes, freed);
        add!(splits, work.splits);
        add!(coalesces, work.coalesces);
        add!(free_list_probes, work.probes);
        add!(order_probes, work.orders);
        add!(history_word_touches, work.history);
        add!(admitted_zeroed_bytes, work.admitted_zero);
        add!(allocation_zeroed_bytes, work.allocation_zero);
        add!(payload_copied_bytes, work.copied);
        add!(metadata_written_bytes, work.metadata_written);
        self.max_steps = self.max_steps.max(work.steps());
        self.max_byte_work = self.max_byte_work.max(work.bytes()?);
        Ok(self)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Usage {
    pub backing_bytes: usize,
    pub metadata_bytes: usize,
    pub free_bytes: usize,
    pub occupied_bytes: usize,
    pub slack_bytes: usize,
    /// No deferred free queue: rejected frees retain their allocated record.
    pub debt_bytes: usize,
    pub counters: Counters,
}

#[derive(Debug)]
pub(super) struct Plan {
    owner: u64,
    revision: u64,
    len: usize,
    line: u32,
    found_order: u8,
    order: u8,
    admission: Option<Admission>,
    work: Work,
    reused: usize,
    counters: Counters,
}

#[derive(Clone, Copy, Debug)]
struct Admission {
    lines: usize,
    order: u8,
    nodes: usize,
    blocks: usize,
    chunks: usize,
    history_words: usize,
    metadata_candidate: usize,
    retained_metadata: usize,
}

impl Plan {
    /// Additional memory coexisting with the old arena during admission. The
    /// owning ObjectHeap reserves this alongside payload cloning/serialization.
    pub fn transient_bytes(&self) -> usize {
        self.admission
            .map_or(0, |a| a.lines * IMMIX_LINE_SIZE + a.metadata_candidate)
    }
}

#[derive(Debug)]
pub(super) struct Arena {
    owner: u64,
    policy: Policy,
    nodes: Vec<Node>,
    chunks: Vec<Chunk>,
    block_chunks: Vec<u32>,
    heads: [u32; ORDERS],
    available: u32,
    revision: u64,
    next_token: u64,
    occupied: usize,
    encoded: usize,
    history_bytes: usize,
    counters: Counters,
}

impl Arena {
    pub fn new(policy: Policy) -> Result<Self> {
        ensure!(
            policy.raw_bytes / IMMIX_LINE_SIZE < NONE as usize,
            "volatile arena exceeds indexed line address space"
        );
        ensure!(
            policy.metadata_bytes >= size_of::<Self>(),
            "volatile arena metadata limit cannot hold fixed state"
        );
        let owner = NEXT_ARENA_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| crate::format_err!("volatile arena identity exhausted"))?;
        Ok(Self {
            owner,
            policy,
            nodes: Vec::new(),
            chunks: Vec::new(),
            block_chunks: Vec::new(),
            heads: [NONE; ORDERS],
            available: 0,
            revision: 0,
            next_token: 1,
            occupied: 0,
            encoded: 0,
            history_bytes: 0,
            counters: Counters::default(),
        })
    }

    pub fn usage(&self) -> Usage {
        let backing = self.nodes.len() * IMMIX_LINE_SIZE;
        Usage {
            backing_bytes: backing,
            metadata_bytes: self.metadata_bytes(),
            free_bytes: backing - self.occupied,
            occupied_bytes: self.occupied,
            slack_bytes: self.occupied - self.encoded,
            debt_bytes: 0,
            counters: self.counters,
        }
    }

    fn metadata_bytes(&self) -> usize {
        size_of::<Self>()
            + self.nodes.capacity() * size_of::<Node>()
            + self.block_chunks.capacity() * size_of::<u32>()
            + self.chunks.capacity() * size_of::<Chunk>()
            + self.history_bytes
    }

    fn admission(&self, order: u8) -> Result<Admission> {
        let remaining =
            self.policy.raw_bytes / BLOCK_SIZE * (BLOCK_SIZE / IMMIX_LINE_SIZE) - self.nodes.len();
        let minimum = (1usize << order).max(BLOCK_SIZE / IMMIX_LINE_SIZE);
        ensure!(
            minimum <= remaining,
            "volatile arena capacity/fragmentation backpressure"
        );
        let largest = 1usize << (usize::BITS - 1 - remaining.leading_zeros());
        let lines = minimum.max(4 * (BLOCK_SIZE / IMMIX_LINE_SIZE)).min(largest);
        let order = lines.trailing_zeros() as u8;
        let nodes = self
            .nodes
            .len()
            .checked_add(lines)
            .context("arena line count overflow")?;
        let blocks = nodes / (BLOCK_SIZE / IMMIX_LINE_SIZE);
        let chunks = self.chunks.len() + 1;
        let history_words = lines.div_ceil(64);
        let metadata_candidate = nodes
            .checked_mul(size_of::<Node>())
            .and_then(|n| n.checked_add(blocks * size_of::<u32>()))
            .and_then(|n| n.checked_add(chunks * size_of::<Chunk>()))
            .and_then(|n| n.checked_add(history_words * size_of::<u64>()))
            .context("arena metadata size overflow")?;
        let retained_metadata = size_of::<Self>() + metadata_candidate + self.history_bytes;
        ensure!(
            retained_metadata <= self.policy.metadata_bytes,
            "volatile arena metadata byte limit reached"
        );
        Ok(Admission {
            lines,
            order,
            nodes,
            blocks,
            chunks,
            history_words,
            metadata_candidate,
            retained_metadata,
        })
    }

    pub fn plan(&self, len: usize) -> Result<Plan> {
        ensure!(len > 0, "volatile arena cannot allocate an empty record");
        let lines = len
            .div_ceil(IMMIX_LINE_SIZE)
            .checked_next_power_of_two()
            .context("arena span overflow")?;
        let order = lines.trailing_zeros() as u8;
        ensure!(
            (order as usize) < ORDERS,
            "volatile arena record span exceeds indexed orders"
        );
        self.revision
            .checked_add(1)
            .context("arena revision exhausted")?;
        self.next_token
            .checked_add(1)
            .context("arena allocation token exhausted")?;
        let candidates = self.available & (u32::MAX << order);
        let admission = if candidates == 0 {
            Some(self.admission(order)?)
        } else {
            None
        };
        let (line, found_order) = match admission {
            Some(a) => (self.nodes.len() as u32, a.order),
            None => {
                let found = candidates.trailing_zeros() as u8;
                (self.heads[found as usize], found)
            }
        };
        let mut work = Work {
            orders: 1,
            allocation_zero: lines * IMMIX_LINE_SIZE,
            copied: len,
            ..Work::default()
        };
        if let Some(a) = admission {
            work.admitted_zero = a.lines * IMMIX_LINE_SIZE;
            work.metadata_written = a.metadata_candidate;
            // Admission pushes a fresh root; the allocation immediately pops it.
            work.probes += 1 + push_probes(self.heads[a.order as usize]);
            work.probes += 2 + usize::from(self.heads[a.order as usize] != NONE);
        } else {
            work.probes += 2 + self.unlink_probes(line);
        }
        for split in (order..found_order).rev() {
            work.splits += 1;
            work.probes += 1 + push_probes(self.heads[split as usize]);
        }
        let reused = if admission.is_some() {
            work.history = lines.div_ceil(64);
            work.check(self.policy)?;
            0
        } else {
            let chunk = self.chunk_for_line(line)?;
            let start = (line - chunk.base) as usize;
            // Charge both the planning read and the later history update before
            // traversing even the first bitmap word.
            work.history = 2 * ((start + lines).div_ceil(64) - start / 64);
            work.check(self.policy)?;
            history_info(&chunk.history, start, lines).1
        };
        let mut counters = self.counters.after(work, reused, 0)?;
        if let Some(a) = admission {
            counters.metadata_overlap_peak_bytes = counters.metadata_overlap_peak_bytes.max(
                self.metadata_bytes()
                    .checked_add(a.metadata_candidate)
                    .context("arena metadata overlap overflow")?,
            );
            counters.admission_transient_peak_bytes = counters
                .admission_transient_peak_bytes
                .max(a.lines * IMMIX_LINE_SIZE + a.metadata_candidate);
        }
        Ok(Plan {
            owner: self.owner,
            revision: self.revision,
            len,
            line,
            found_order,
            order,
            admission,
            work,
            reused,
            counters,
        })
    }

    pub fn allocate(
        &mut self,
        bytes: &[u8],
        plan: Plan,
    ) -> Result<(Allocation, ObjectRecordLocation)> {
        ensure!(
            plan.owner == self.owner && plan.revision == self.revision && bytes.len() == plan.len,
            "stale volatile allocation plan"
        );
        // Every allocation below is fallible and precedes any arena mutation.
        if let Some(a) = plan.admission {
            let mut nodes = reserved_vec::<Node>(a.nodes)?;
            nodes.extend_from_slice(&self.nodes);
            nodes.resize(a.nodes, Node::EMPTY);
            let mut blocks = reserved_vec::<u32>(a.blocks)?;
            blocks.extend_from_slice(&self.block_chunks);
            blocks.resize(a.blocks, self.chunks.len() as u32);
            let mut chunks = reserved_vec::<Chunk>(a.chunks)?;
            let mut body = reserved_vec::<u8>(a.lines * IMMIX_LINE_SIZE)?;
            body.resize(a.lines * IMMIX_LINE_SIZE, 0);
            let mut history = reserved_vec::<u64>(a.history_words)?;
            history.resize(a.history_words, 0);
            chunks.append(&mut self.chunks);
            chunks.push(Chunk {
                base: plan.line,
                order: a.order,
                bytes: body.into_boxed_slice(),
                history: history.into_boxed_slice(),
            });
            self.nodes = nodes;
            self.block_chunks = blocks;
            self.chunks = chunks;
            self.history_bytes += a.history_words * size_of::<u64>();
            debug_assert_eq!(self.metadata_bytes(), a.retained_metadata);
            self.push(plan.line, a.order);
        }
        self.unlink(plan.line);
        let mut order = plan.found_order;
        while order > plan.order {
            order -= 1;
            self.push(plan.line + (1u32 << order), order);
        }
        let token = self.next_token;
        self.next_token += 1;
        self.nodes[plan.line as usize] = Node {
            token,
            len: bytes.len(),
            order,
            state: USED,
            ..Node::EMPTY
        };
        let chunk_index =
            self.block_chunks[plan.line as usize / (BLOCK_SIZE / IMMIX_LINE_SIZE)] as usize;
        let chunk = &mut self.chunks[chunk_index];
        let local_line = (plan.line - chunk.base) as usize;
        set_history(&mut chunk.history, local_line, 1usize << order);
        let start = local_line * IMMIX_LINE_SIZE;
        let span = (1usize << order) * IMMIX_LINE_SIZE;
        chunk.bytes[start..start + span].fill(0);
        chunk.bytes[start..start + bytes.len()].copy_from_slice(bytes);
        let offset = plan.line as usize * IMMIX_LINE_SIZE;
        let location = ObjectRecordLocation {
            chunk_start_block: chunk.base / (BLOCK_SIZE / IMMIX_LINE_SIZE) as u32,
            chunk_blocks: ((1usize << chunk.order) / (BLOCK_SIZE / IMMIX_LINE_SIZE)) as u32,
            data_block: (offset / BLOCK_SIZE) as u32,
            data_offset: (offset % BLOCK_SIZE) as u32,
            record_len: bytes.len() as u64,
        };
        self.occupied += span;
        self.encoded += bytes.len();
        self.revision += 1;
        self.counters = plan.counters;
        debug_assert_eq!(plan.work.allocation_zero, span);
        debug_assert!(plan.reused <= span);
        Ok((
            Allocation {
                owner: self.owner,
                line: plan.line,
                order,
                token,
                len: bytes.len(),
            },
            location,
        ))
    }

    pub fn release(&mut self, allocation: Allocation) -> Result<()> {
        ensure!(allocation.owner == self.owner, "foreign volatile body free");
        let node = self
            .nodes
            .get(allocation.line as usize)
            .context("volatile body out of bounds")?;
        ensure!(
            node.state == USED
                && node.token == allocation.token
                && node.order == allocation.order
                && node.len == allocation.len,
            "stale or double volatile body free"
        );
        let chunk = self.chunk_for_line(allocation.line)?;
        let (base, root_order) = (chunk.base, chunk.order);
        self.revision
            .checked_add(1)
            .context("arena revision exhausted")?;
        let mut line = allocation.line;
        let mut order = allocation.order;
        let mut work = Work::default();
        while order < root_order {
            work.orders += 1;
            let buddy = base + ((line - base) ^ (1u32 << order));
            let other = self.nodes[buddy as usize];
            if other.state != FREE || other.order != order {
                break;
            }
            work.probes += 1 + self.unlink_probes(buddy);
            work.coalesces += 1;
            line = line.min(buddy);
            order += 1;
        }
        work.probes += 1 + push_probes(self.heads[order as usize]);
        work.check(self.policy)?;
        let span = (1usize << allocation.order) * IMMIX_LINE_SIZE;
        let counters = self.counters.after(work, 0, span)?;
        // Planning completed: rejection above retains the allocated body and its
        // charged record. Coalescing below uses only existing indexed metadata.
        let mut current = allocation.line;
        let mut level = allocation.order;
        self.nodes[current as usize] = Node::EMPTY;
        while level < order {
            let buddy = base + ((current - base) ^ (1u32 << level));
            self.unlink(buddy);
            self.nodes[buddy as usize] = Node::EMPTY;
            current = current.min(buddy);
            level += 1;
        }
        self.push(current, level);
        self.occupied -= span;
        self.encoded -= allocation.len;
        self.revision += 1;
        self.counters = counters;
        Ok(())
    }

    fn chunk_for_line(&self, line: u32) -> Result<&Chunk> {
        let index = *self
            .block_chunks
            .get(line as usize / (BLOCK_SIZE / IMMIX_LINE_SIZE))
            .context("volatile address outside arena")?;
        self.chunks
            .get(index as usize)
            .context("invalid volatile chunk index")
    }

    /// Range access has no allocation/admission-size restriction. The heap's
    /// generation-checked record establishes ownership and bounds before entry.
    pub fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
        if len == 0 {
            ensure!(
                offset <= self.nodes.len() * IMMIX_LINE_SIZE,
                "volatile empty range outside arena"
            );
            return Ok(Vec::new());
        }
        let line = u32::try_from(offset / IMMIX_LINE_SIZE).context("volatile address overflow")?;
        let chunk = self.chunk_for_line(line)?;
        let start = offset - chunk.base as usize * IMMIX_LINE_SIZE;
        let end = start.checked_add(len).context("volatile range overflow")?;
        Ok(chunk
            .bytes
            .get(start..end)
            .context("volatile range crosses backing chunk")?
            .to_vec())
    }

    #[cfg(test)]
    pub fn line_mark_for_offset(&self, offset: usize) -> Result<bool> {
        let line = u32::try_from(offset / IMMIX_LINE_SIZE)?;
        let chunk = self.chunk_for_line(line)?;
        for order in 0..=chunk.order {
            let start = chunk.base + ((line - chunk.base) & !((1u32 << order) - 1));
            let node = self.nodes[start as usize];
            if node.state == USED && node.order == order {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn unlink_probes(&self, line: u32) -> usize {
        let node = self.nodes[line as usize];
        2 + usize::from(node.next != NONE)
    }

    fn unlink(&mut self, line: u32) {
        let node = self.nodes[line as usize];
        debug_assert_eq!(node.state, FREE);
        if node.prev == NONE {
            self.heads[node.order as usize] = node.next;
        } else {
            self.nodes[node.prev as usize].next = node.next;
        }
        if node.next != NONE {
            self.nodes[node.next as usize].prev = node.prev;
        }
        if self.heads[node.order as usize] == NONE {
            self.available &= !(1u32 << node.order);
        }
        self.nodes[line as usize] = Node::EMPTY;
    }

    fn push(&mut self, line: u32, order: u8) {
        let next = self.heads[order as usize];
        self.nodes[line as usize] = Node {
            next,
            order,
            state: FREE,
            ..Node::EMPTY
        };
        if next != NONE {
            self.nodes[next as usize].prev = line;
        }
        self.heads[order as usize] = line;
        self.available |= 1u32 << order;
    }
}

fn push_probes(head: u32) -> usize {
    2 + usize::from(head != NONE)
}

fn reserved_vec<T>(capacity: usize) -> Result<Vec<T>> {
    let mut result = Vec::new();
    result.try_reserve_exact(capacity)?;
    ensure!(
        result.capacity() == capacity,
        "arena allocator exceeded reserved capacity"
    );
    Ok(result)
}

fn word_mask(word: usize, start: usize, end: usize) -> u64 {
    let low = start.saturating_sub(word * 64).min(64);
    let high = end.saturating_sub(word * 64).min(64);
    (u64::MAX.checked_shl(low as u32).unwrap_or(0))
        & (u64::MAX.checked_shr((64 - high) as u32).unwrap_or(0))
}

fn history_info(history: &[u64], start: usize, lines: usize) -> (usize, usize) {
    let end = start + lines;
    let mut reused = 0;
    for word in start / 64..end.div_ceil(64) {
        reused += (history[word] & word_mask(word, start, end)).count_ones() as usize;
    }
    (end.div_ceil(64) - start / 64, reused * IMMIX_LINE_SIZE)
}

fn set_history(history: &mut [u64], start: usize, lines: usize) {
    let end = start + lines;
    for word in start / 64..end.div_ceil(64) {
        history[word] |= word_mask(word, start, end);
    }
}

#[cfg(test)]
#[path = "arena/tests.rs"]
mod tests;
