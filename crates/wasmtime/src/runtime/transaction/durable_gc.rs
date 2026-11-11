//! Bounded durable tracing of a fixed, quiescent persistent graph.
//!
//! The caller retains the graph, root cut, and identity generation until this
//! cycle completes or is abandoned. This module never serializes heap objects,
//! reclaims storage, or opens a separate journal. Sink success means the entire
//! payload is committed in the main transaction log. Any sink error requires
//! reconstruction from committed records, including when the write committed.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::fmt;

pub(crate) mod cleaner;
pub(crate) mod context;
pub mod page_store;
pub mod paged;
#[cfg(feature = "transaction-gc-reference")]
pub(crate) mod reference;

const MAGIC: &[u8; 4] = b"DGC1";
const VERSION: u8 = 1;
const HEADER: usize = 112;
const ENTRY_BOUND: usize = 21;
const CHECKSUM: usize = 8;

/// Schema-level payload bound, independent of the current scheduling policy.
pub const MAX_RECORD_BYTES: usize = 16 * 1024 * 1024;

/// Durable graph cut. These values are interpreted and protected by the adapter.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GcView {
    /// Store identity generation; identities must never alias across generations.
    pub generation: u64,
    /// Consistent committed application publication cut protected for this cycle.
    pub publication_cut: u64,
    /// Allocation frontier covered by this cycle's eventual liveness evidence.
    pub birth_frontier: u64,
}

/// Maximum physical decoding bytes and logical work for one graph callback.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReadBudget {
    /// Maximum bytes read or decoded, including object headers and scalar spans.
    pub bytes: u64,
    /// Maximum adapter work units, including validation and root enumeration.
    pub work: u64,
}

/// One bounded graph read. Every non-yield result consumes one edge/read unit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScanRead {
    /// A reference or scalar/null span, followed by a strictly larger cursor.
    Item {
        /// Validated durable target; `None` represents a scalar or null span.
        target: Option<u64>,
        /// Stable next position in the retained graph view, starting from zero.
        next_cursor: u64,
        /// Bytes actually read or decoded, at most the supplied byte budget.
        bytes: u64,
        /// Nonzero logical work, at most the supplied work budget.
        work: u64,
    },
    /// The root list or object's edge stream is exhausted and validated.
    End {
        /// Bytes spent validating the end of the stream.
        bytes: u64,
        /// Nonzero work spent validating the end of the stream.
        work: u64,
    },
    /// No progress fits; the caller may retry with a larger slice budget.
    Yield,
}

/// Cursor-based access to a graph fixed for the entire cycle, including recovery.
///
/// The adapter validates every root and target as an existing persistent object
/// in `view`. A cursor must resume without decoding the whole object or root
/// list. Calls must stay within their budgets even when returning an error.
/// Root enumeration includes any conservatively retained runtime targets, but
/// never persists transient objects. No callback may mutate the protected graph.
pub trait GcGraph {
    /// An invalid graph or inability to read its retained source view.
    type Error;

    /// Read a bounded part of the captured root manifest.
    fn root_at(
        &mut self,
        view: GcView,
        cursor: u64,
        budget: ReadBudget,
    ) -> Result<ScanRead, Self::Error>;

    /// Read a bounded part of one durable object's outgoing edge stream.
    fn edge_at(
        &mut self,
        view: GcView,
        object: u64,
        cursor: u64,
        budget: ReadBudget,
    ) -> Result<ScanRead, Self::Error>;
}

/// Independent bounds for a CPU slice; reaching any bound yields to the caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SliceBudget {
    /// Maximum graph callbacks, including end-of-stream validations and roots.
    pub edges: u64,
    /// Maximum bytes read or decoded by graph callbacks.
    pub bytes: u64,
    /// Maximum logical work charged by graph callbacks.
    pub work: u64,
}

/// Durable batching policy. Time values use the caller's monotonic clock units.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GcConfig {
    /// Maximum complete encoded payload, including framing and checksum.
    pub max_batch_bytes: usize,
    /// Maximum cumulative graph work between commits, even for alias-only scans.
    pub max_batch_work: u64,
    /// Scheduler-checked maximum buffered age; zero requests immediate flushing.
    pub max_buffered_age: u64,
}

impl Default for GcConfig {
    fn default() -> Self {
        Self {
            max_batch_bytes: 64 * 1024,
            max_batch_work: 16 * 1024,
            max_buffered_age: 100,
        }
    }
}

impl GcConfig {
    fn validate(self) -> Result<Self, GcError> {
        if self.max_batch_bytes < HEADER + CHECKSUM + 2 * ENTRY_BOUND
            || self.max_batch_bytes > MAX_RECORD_BYTES
            || self.max_batch_work == 0
        {
            return Err(GcError::InvalidConfig);
        }
        Ok(self)
    }
}

/// Logical tracing phase. Physical cleaning is deliberately outside this module.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GcPhase {
    /// Capturing roots with a durable root cursor.
    Roots,
    /// Tracing discovered identities with durable per-object cursors.
    Marking,
    /// Tracing finished; a published checkpoint is still required.
    Marked,
    /// A committed, published checkpoint proves completed liveness.
    Complete,
}

/// Counts describing one frontier without copying the mark set.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrontierReport {
    /// Root enumeration, marking, or completion state.
    pub phase: GcPhase,
    /// Position in the captured root list.
    pub root_cursor: u64,
    /// Distinct discovered durable identities.
    pub discovered: usize,
    /// Discovered objects not yet fully scanned.
    pub pending: usize,
    /// Cumulative logical graph work.
    pub work: u64,
}

/// Why the scheduler should commit the buffered batch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FlushReason {
    /// Another worst-case graph read would exceed the encoded-byte limit.
    Bytes,
    /// Cumulative work reached the durable-batch limit.
    Work,
    /// The oldest buffered change reached its maximum age.
    Age,
    /// Completion of tracing requires durable publication before checkpointing.
    Phase,
    /// The caller explicitly requested durable progress.
    Explicit,
}

/// Working progress is speculative until the sink commits its batch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GcReport {
    /// Stable cycle identity.
    pub epoch: u64,
    /// Sequence that will be supplied to the next sink call.
    pub next_sequence: u64,
    /// Speculative frontier, potentially ahead of recovery.
    pub working: FrontierReport,
    /// Last committed frontier; absent before the first successful flush.
    pub durable: Option<FrontierReport>,
    /// Conservative upper bound on the pending encoded payload size.
    pub buffered_bytes: usize,
    /// Work repeated after a crash before the next successful flush.
    pub buffered_work: u64,
    /// Scheduler action required by the batching policy.
    pub flush_reason: Option<FlushReason>,
    /// A sink or graph contract failure requires recovery before more work.
    pub requires_replay: bool,
    /// Checkpoint chunk construction temporarily freezes tracing.
    pub checkpoint_active: bool,
}

/// Work consumed by this slice. A slice never invokes the sink.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SliceReport {
    /// Graph callbacks completed, counting root and end-of-stream reads.
    pub edges: u64,
    /// Graph bytes actually read or decoded.
    pub bytes: u64,
    /// Logical graph work consumed.
    pub work: u64,
    /// The adapter could not fit its next read in the remaining budget.
    pub read_yielded: bool,
}

/// Protocol or validation failure. Corruption never grants reclamation authority.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GcError {
    /// Batching limits cannot encode even one bounded unit of progress.
    InvalidConfig,
    /// The collector is stopped until rebuilt from committed records.
    RequiresReplay,
    /// The graph callback exceeded its budget or returned an invalid cursor.
    GraphContract,
    /// Buffered work must be flushed first.
    NeedsFlush,
    /// A checkpoint is being built and freezes the committed frontier.
    CheckpointActive,
    /// A sequence, cursor, or work counter cannot advance without overflowing.
    Overflow,
    /// A committed payload is malformed, inconsistent, or has a bad checksum.
    Corrupt,
    /// The payload schema version is unsupported.
    SchemaVersion,
    /// A committed sequence is missing, reordered, or belongs to another epoch.
    Sequence,
    /// Recovery has no published cycle or has an incomplete selected checkpoint.
    Incomplete,
}

impl fmt::Display for GcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "durable GC: {self:?}")
    }
}

impl core::error::Error for GcError {}

/// A bounded slice failed either locally or while accessing the retained graph.
#[derive(Debug)]
pub enum SliceError<E> {
    /// Invalid local state or graph callback contract.
    Protocol(GcError),
    /// Invalid roots/edges or unavailable source data; completion is forbidden.
    Graph(E),
}

/// A sink error may represent an already committed record; never retry in place.
#[derive(Debug)]
pub enum FlushError<E> {
    /// Invalid local state before any sink call.
    Protocol(GcError),
    /// Unknown durable outcome. Rebuild from committed main-log records.
    Sink(E),
}

impl<E: fmt::Display> fmt::Display for SliceError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protocol(error) => error.fmt(f),
            Self::Graph(error) => write!(f, "durable GC graph: {error}"),
        }
    }
}

impl<E: fmt::Display> fmt::Display for FlushError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protocol(error) => error.fmt(f),
            Self::Sink(error) => write!(f, "durable GC sink outcome requires replay: {error}"),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> core::error::Error for SliceError<E> {}
impl<E: fmt::Debug + fmt::Display> core::error::Error for FlushError<E> {}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ObjectProgress {
    cursor: u64,
    complete: bool,
    root: bool,
}

#[derive(Debug)]
struct Frontier {
    phase: GcPhase,
    root_cursor: u64,
    work: u64,
    objects: BTreeMap<u64, ObjectProgress>,
    pending: BTreeSet<u64>,
}

impl Frontier {
    fn empty() -> Self {
        Self {
            phase: GcPhase::Roots,
            root_cursor: 0,
            work: 0,
            objects: BTreeMap::new(),
            pending: BTreeSet::new(),
        }
    }

    fn report(&self) -> FrontierReport {
        FrontierReport {
            phase: self.phase,
            root_cursor: self.root_cursor,
            discovered: self.objects.len(),
            pending: self.pending.len(),
            work: self.work,
        }
    }

    fn install(&mut self, id: u64, progress: ObjectProgress) {
        self.objects.insert(id, progress);
        if progress.complete {
            self.pending.remove(&id);
        } else {
            self.pending.insert(id);
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Update {
    progress: ObjectProgress,
    discovered: bool,
}

#[derive(Debug)]
struct Checkpoint {
    covered: u64,
    first: u64,
    last: Option<u64>,
    count: u64,
    digest: u64,
}

/// Evidence for a committed completed liveness snapshot, retained across recovery.
///
/// The parent must retain all referenced checkpoint chunks and the application
/// history required by `view`. This evidence covers only that fixed graph cut;
/// it does not authorize dropping later allocations or reader-pinned records.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LivenessEvidence {
    /// Stable collection identity.
    pub epoch: u64,
    /// Protected application graph and allocation coverage.
    pub view: GcView,
    /// First checkpoint chunk sequence (or publication sequence for an empty set).
    pub first_sequence: u64,
    /// Committed checkpoint publication record.
    pub published_sequence: u64,
    /// Mark-progress sequence covered by this checkpoint.
    pub covered_sequence: u64,
    /// Number of live durable identities.
    pub live_objects: u64,
}

/// One synchronous GC batch may be in flight; sink failure stops this instance.
#[derive(Debug)]
pub struct DurableGc {
    epoch: u64,
    view: GcView,
    config: GcConfig,
    next_sequence: u64,
    working: Frontier,
    committed: Frontier,
    started: bool,
    dirty: bool,
    since: u64,
    updates: BTreeMap<u64, Update>,
    poisoned: bool,
    checkpoint: Option<Checkpoint>,
    evidence: Option<LivenessEvidence>,
}

impl DurableGc {
    /// Alias for `start`, convenient for runtime adapters constructing a cycle.
    pub fn new(epoch: u64, view: GcView, config: GcConfig, now: u64) -> Result<Self, GcError> {
        Self::start(epoch, view, config, now)
    }

    /// Begin a cycle without enumerating roots or performing I/O.
    pub fn start(epoch: u64, view: GcView, config: GcConfig, now: u64) -> Result<Self, GcError> {
        Ok(Self {
            epoch,
            view,
            config: config.validate()?,
            next_sequence: 0,
            working: Frontier::empty(),
            committed: Frontier::empty(),
            started: false,
            dirty: true,
            since: now,
            updates: BTreeMap::new(),
            poisoned: false,
            checkpoint: None,
            evidence: None,
        })
    }

    /// Stable cycle identity.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Sequence reserved for the next atomic sink append, starting at zero.
    pub fn next_sequence(&self) -> u64 {
        self.next_sequence
    }

    /// True only after completed liveness evidence has committed.
    pub fn complete(&self) -> bool {
        !self.poisoned && self.evidence.is_some()
    }

    /// Committed completed liveness evidence; speculative progress is never exposed.
    pub fn liveness_evidence(&self) -> Option<LivenessEvidence> {
        if self.poisoned { None } else { self.evidence }
    }

    /// Enumerate completed live identities lazily, without copying the mark set.
    pub fn live_ids(&self) -> Option<impl Iterator<Item = u64> + '_> {
        self.complete()
            .then(|| self.committed.objects.keys().copied())
    }

    fn ensure_ready(&self) -> Result<(), GcError> {
        if self.poisoned {
            Err(GcError::RequiresReplay)
        } else {
            Ok(())
        }
    }

    fn buffered_bound(&self) -> usize {
        if self.dirty {
            HEADER + CHECKSUM + self.updates.len() * ENTRY_BOUND
        } else {
            0
        }
    }

    /// Explain whether buffered progress should be committed by the scheduler.
    pub fn flush_reason(&self, now: u64, explicit: bool) -> Option<FlushReason> {
        if !self.dirty {
            return None;
        }
        if explicit {
            Some(FlushReason::Explicit)
        } else if self.buffered_bound() + 2 * ENTRY_BOUND > self.config.max_batch_bytes {
            Some(FlushReason::Bytes)
        } else if self.working.work - self.committed.work >= self.config.max_batch_work {
            Some(FlushReason::Work)
        } else if self.working.phase == GcPhase::Marked {
            Some(FlushReason::Phase)
        } else if now.saturating_sub(self.since) >= self.config.max_buffered_age {
            Some(FlushReason::Age)
        } else {
            None
        }
    }

    /// Return working and committed progress with scheduler flush hints.
    pub fn report(&self, now: u64) -> GcReport {
        GcReport {
            epoch: self.epoch,
            next_sequence: self.next_sequence,
            working: self.working.report(),
            durable: self.started.then(|| self.committed.report()),
            buffered_bytes: self.buffered_bound(),
            buffered_work: self.working.work - self.committed.work,
            flush_reason: self.flush_reason(now, false),
            requires_replay: self.poisoned,
            checkpoint_active: self.checkpoint.is_some(),
        }
    }

    fn update(&mut self, id: u64, progress: ObjectProgress) {
        let discovered = self
            .updates
            .get(&id)
            .map_or(!self.committed.objects.contains_key(&id), |u| u.discovered);
        self.working.install(id, progress);
        self.updates.insert(
            id,
            Update {
                progress,
                discovered,
            },
        );
    }

    /// Execute a bounded slice without flushing. Flush when `report` requests it.
    ///
    /// Root enumeration and end validations count toward the same edge/work
    /// limits as object scans. A graph error stops the collector so that an
    /// incomplete or malformed graph cannot produce completed liveness evidence.
    pub fn slice<G: GcGraph>(
        &mut self,
        graph: &mut G,
        budget: SliceBudget,
        now: u64,
    ) -> Result<SliceReport, SliceError<G::Error>> {
        self.ensure_ready().map_err(SliceError::Protocol)?;
        if self.checkpoint.is_some() {
            return Err(SliceError::Protocol(GcError::CheckpointActive));
        }
        let mut report = SliceReport::default();
        while report.edges < budget.edges && report.work < budget.work {
            if self.flush_reason(now, false).is_some()
                || matches!(self.working.phase, GcPhase::Marked | GcPhase::Complete)
            {
                break;
            }
            let remaining_work =
                self.config.max_batch_work - (self.working.work - self.committed.work);
            let read_budget = ReadBudget {
                bytes: budget.bytes - report.bytes,
                work: (budget.work - report.work)
                    .min(remaining_work)
                    .min(u64::MAX - self.working.work),
            };
            if read_budget.work == 0 {
                return Err(SliceError::Protocol(GcError::Overflow));
            }
            let source = if self.working.phase == GcPhase::Roots {
                None
            } else {
                self.working.pending.first().copied()
            };
            let cursor = source.map_or(self.working.root_cursor, |id| {
                self.working.objects[&id].cursor
            });
            let read = match source {
                None => graph.root_at(self.view, cursor, read_budget),
                Some(id) => graph.edge_at(self.view, id, cursor, read_budget),
            };
            let read = match read {
                Ok(read) => read,
                Err(error) => {
                    self.poisoned = true;
                    return Err(SliceError::Graph(error));
                }
            };
            let (bytes, work) = match read {
                ScanRead::Item { bytes, work, .. } | ScanRead::End { bytes, work } => (bytes, work),
                ScanRead::Yield => {
                    report.read_yielded = true;
                    break;
                }
            };
            if bytes > read_budget.bytes
                || work == 0
                || work > read_budget.work
                || matches!(read, ScanRead::Item { next_cursor, .. } if next_cursor <= cursor)
            {
                self.poisoned = true;
                return Err(SliceError::Protocol(GcError::GraphContract));
            }
            if !self.dirty {
                self.since = now;
                self.dirty = true;
            }
            report.edges += 1;
            report.bytes += bytes;
            report.work += work;
            self.working.work += work;
            match read {
                ScanRead::Item {
                    target,
                    next_cursor,
                    ..
                } => {
                    if let Some(id) = source {
                        let mut progress = self.working.objects[&id];
                        progress.cursor = next_cursor;
                        self.update(id, progress);
                    } else {
                        self.working.root_cursor = next_cursor;
                    }
                    if let Some(id) = target {
                        let mut progress =
                            self.working.objects.get(&id).copied().unwrap_or_default();
                        if source.is_none() {
                            progress.root = true;
                        }
                        if !self.working.objects.contains_key(&id)
                            || self.working.objects[&id] != progress
                        {
                            self.update(id, progress);
                        }
                    }
                }
                ScanRead::End { .. } => {
                    if let Some(id) = source {
                        let mut progress = self.working.objects[&id];
                        progress.complete = true;
                        self.update(id, progress);
                    } else {
                        self.working.phase = GcPhase::Marking;
                    }
                    if self.working.phase == GcPhase::Marking && self.working.pending.is_empty() {
                        self.working.phase = GcPhase::Marked;
                    }
                }
                ScanRead::Yield => unreachable!(),
            }
        }
        Ok(report)
    }

    fn frame(&self, kind: u8, covered: u64, count: u64, digest: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.config.max_batch_bytes.min(4096));
        out.extend_from_slice(MAGIC);
        out.push(VERSION);
        out.push(kind);
        out.push(phase_byte(self.working.phase));
        out.push(0);
        for value in [
            self.epoch,
            self.next_sequence,
            self.view.generation,
            self.view.publication_cut,
            self.view.birth_frontier,
            self.working.root_cursor,
            self.working.work,
            covered,
            count,
            digest,
            0,
            0,
            0,
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        debug_assert_eq!(out.len(), HEADER);
        out
    }

    fn send<E>(
        &mut self,
        mut payload: Vec<u8>,
        sink: &mut impl FnMut(u64, u64, &[u8]) -> Result<(), E>,
    ) -> Result<(), FlushError<E>> {
        let next = self
            .next_sequence
            .checked_add(1)
            .ok_or(FlushError::Protocol(GcError::Overflow))?;
        let digest = checksum(&payload);
        payload.extend_from_slice(&digest.to_le_bytes());
        if payload.len() > self.config.max_batch_bytes {
            return Err(FlushError::Protocol(GcError::InvalidConfig));
        }
        if let Err(error) = sink(self.epoch, self.next_sequence, &payload) {
            self.poisoned = true;
            return Err(FlushError::Sink(error));
        }
        self.next_sequence = next;
        Ok(())
    }

    /// Atomically append one buffered batch through the parent's main-log sink.
    ///
    /// Returns false when there is no buffered progress. Sink success must mean
    /// committed, not merely queued or appended. Any error makes retrying this
    /// instance illegal because commit outcome may be uncertain.
    pub fn flush<E>(
        &mut self,
        _now: u64,
        mut sink: impl FnMut(u64, u64, &[u8]) -> Result<(), E>,
    ) -> Result<bool, FlushError<E>> {
        self.ensure_ready().map_err(FlushError::Protocol)?;
        if self.checkpoint.is_some() {
            return Err(FlushError::Protocol(GcError::CheckpointActive));
        }
        if !self.dirty {
            return Ok(false);
        }
        let mut payload = self.frame(
            if self.started { 1 } else { 0 },
            0,
            self.updates.len() as u64,
            0,
        );
        encode_updates(&mut payload, self.updates.iter().map(|(&id, u)| (id, *u)));
        self.send(payload, &mut sink)?;
        for (id, update) in core::mem::take(&mut self.updates) {
            self.committed.install(id, update.progress);
        }
        self.committed.phase = self.working.phase;
        self.committed.root_cursor = self.working.root_cursor;
        self.committed.work = self.working.work;
        self.started = true;
        self.dirty = false;
        Ok(true)
    }

    /// Append at most one bounded checkpoint chunk or its constant-size manifest.
    ///
    /// Flush first. Tracing is frozen until the manifest commits, so checkpoint
    /// construction neither clones the mark set nor scans a changing frontier.
    /// Returns true when the manifest has committed. Every call makes at most
    /// one sink call and writes at most `max_bytes` and `max_batch_bytes` bytes.
    /// Unpublished chunks never replace a previous checkpoint. A completed trace
    /// gains reclamation evidence only when this manifest is committed.
    pub fn checkpoint_step<E>(
        &mut self,
        max_bytes: usize,
        mut sink: impl FnMut(u64, u64, &[u8]) -> Result<(), E>,
    ) -> Result<bool, FlushError<E>> {
        self.ensure_ready().map_err(FlushError::Protocol)?;
        if self.dirty || !self.started {
            return Err(FlushError::Protocol(GcError::NeedsFlush));
        }
        let limit = max_bytes.min(self.config.max_batch_bytes);
        if limit < HEADER + CHECKSUM + ENTRY_BOUND {
            return Err(FlushError::Protocol(GcError::InvalidConfig));
        }
        if self.checkpoint.is_none() {
            self.checkpoint = Some(Checkpoint {
                covered: self.next_sequence - 1,
                first: self.next_sequence,
                last: None,
                count: 0,
                digest: 0,
            });
        }
        let checkpoint = self.checkpoint.as_ref().unwrap();
        let capacity = (limit - HEADER - CHECKSUM) / ENTRY_BOUND;
        let lower = checkpoint
            .last
            .map_or(core::ops::Bound::Unbounded, core::ops::Bound::Excluded);
        let entries: Vec<_> = self
            .committed
            .objects
            .range((lower, core::ops::Bound::Unbounded))
            .take(capacity)
            .map(|(&id, &progress)| {
                (
                    id,
                    Update {
                        progress,
                        discovered: false,
                    },
                )
            })
            .collect();
        if !entries.is_empty() {
            let mut payload = self.frame(
                2,
                checkpoint.covered,
                entries.len() as u64,
                checkpoint.digest,
            );
            encode_updates(&mut payload, entries.iter().copied());
            let digest = chain(checkpoint.digest, &payload[HEADER..]);
            self.send(payload, &mut sink)?;
            let checkpoint = self.checkpoint.as_mut().unwrap();
            checkpoint.count += entries.len() as u64;
            checkpoint.last = Some(entries.last().unwrap().0);
            checkpoint.digest = digest;
            return Ok(false);
        }
        let payload = self.frame(3, checkpoint.covered, checkpoint.count, checkpoint.digest);
        self.send(payload, &mut sink)?;
        let checkpoint = self.checkpoint.take().unwrap();
        if matches!(self.committed.phase, GcPhase::Marked | GcPhase::Complete) {
            self.evidence = Some(LivenessEvidence {
                epoch: self.epoch,
                view: self.view,
                first_sequence: checkpoint.first,
                published_sequence: self.next_sequence - 1,
                covered_sequence: checkpoint.covered,
                live_objects: checkpoint.count,
            });
            self.committed.phase = GcPhase::Complete;
            self.working.phase = GcPhase::Complete;
        }
        Ok(true)
    }
}

fn phase_byte(phase: GcPhase) -> u8 {
    match phase {
        GcPhase::Roots => 0,
        GcPhase::Marking => 1,
        GcPhase::Marked => 2,
        GcPhase::Complete => 3,
    }
}

fn checksum(bytes: &[u8]) -> u64 {
    chain(0xcbf29ce484222325, bytes)
}

fn chain(mut digest: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        digest = (digest ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
    }
    digest
}

fn varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 128 {
        out.push(value as u8 | 128);
        value >>= 7;
    }
    out.push(value as u8);
}

fn encode_updates(out: &mut Vec<u8>, entries: impl IntoIterator<Item = (u64, Update)>) {
    let mut previous = 0;
    for (id, update) in entries {
        varint(out, id - previous);
        out.push(
            u8::from(update.discovered)
                | (u8::from(update.progress.complete) << 1)
                | (u8::from(update.progress.root) << 2),
        );
        varint(out, update.progress.cursor);
        previous = id;
    }
}

#[cfg(test)]
#[path = "durable_gc/tests.rs"]
mod tests;

struct Decoded {
    kind: u8,
    phase: GcPhase,
    epoch: u64,
    sequence: u64,
    view: GcView,
    root_cursor: u64,
    work: u64,
    covered: u64,
    count: u64,
    digest: u64,
    entries: Vec<(u64, Update)>,
    checksum: u64,
}

fn read_varint(bytes: &[u8], offset: &mut usize) -> Result<u64, GcError> {
    let mut value = 0;
    for shift in (0..70).step_by(7) {
        let byte = *bytes.get(*offset).ok_or(GcError::Corrupt)?;
        *offset += 1;
        if shift == 63 && byte > 1 {
            return Err(GcError::Corrupt);
        }
        value |= u64::from(byte & 127) << shift;
        if byte < 128 {
            if shift != 0 && byte == 0 {
                return Err(GcError::Corrupt);
            }
            return Ok(value);
        }
    }
    Err(GcError::Corrupt)
}

fn decode(payload: &[u8]) -> Result<Decoded, GcError> {
    if payload.len() < HEADER + CHECKSUM
        || payload.len() > MAX_RECORD_BYTES
        || &payload[..4] != MAGIC
    {
        return Err(GcError::Corrupt);
    }
    if payload[4] != VERSION {
        return Err(GcError::SchemaVersion);
    }
    let word = |index: usize| u64::from_le_bytes(payload[index..index + 8].try_into().unwrap());
    let expected = word(payload.len() - CHECKSUM);
    if checksum(&payload[..payload.len() - CHECKSUM]) != expected
        || payload[5] > 3
        || payload[7] != 0
        || word(88) != 0
        || word(96) != 0
        || word(104) != 0
    {
        return Err(GcError::Corrupt);
    }
    let phase = match payload[6] {
        0 => GcPhase::Roots,
        1 => GcPhase::Marking,
        2 => GcPhase::Marked,
        3 => GcPhase::Complete,
        _ => return Err(GcError::Corrupt),
    };
    let count = word(72);
    let body = &payload[HEADER..payload.len() - CHECKSUM];
    let mut entries = Vec::new();
    if payload[5] != 3 {
        if count > (body.len() / 3) as u64 {
            return Err(GcError::Corrupt);
        }
        let mut offset = 0;
        let mut previous = 0u64;
        for index in 0..count {
            let delta = read_varint(body, &mut offset)?;
            if index != 0 && delta == 0 {
                return Err(GcError::Corrupt);
            }
            let id = previous.checked_add(delta).ok_or(GcError::Corrupt)?;
            let flags = *body.get(offset).ok_or(GcError::Corrupt)?;
            offset += 1;
            if flags & !7 != 0 {
                return Err(GcError::Corrupt);
            }
            let cursor = read_varint(body, &mut offset)?;
            entries.push((
                id,
                Update {
                    discovered: flags & 1 != 0,
                    progress: ObjectProgress {
                        cursor,
                        complete: flags & 2 != 0,
                        root: flags & 4 != 0,
                    },
                },
            ));
            previous = id;
        }
        if offset != body.len() {
            return Err(GcError::Corrupt);
        }
    } else if !body.is_empty() {
        return Err(GcError::Corrupt);
    }
    Ok(Decoded {
        kind: payload[5],
        phase,
        epoch: word(8),
        sequence: word(16),
        view: GcView {
            generation: word(24),
            publication_cut: word(32),
            birth_frontier: word(40),
        },
        root_cursor: word(48),
        work: word(56),
        covered: word(64),
        count,
        digest: word(80),
        entries,
        checksum: expected,
    })
}

/// Reconstruct a single epoch from committed main-log payloads only.
///
/// Feed either the cycle start and its complete committed tail, or the first
/// chunk of a selected published checkpoint and its complete tail. Never feed
/// appended-but-uncommitted records. Integrity uses a noncryptographic checksum;
/// authenticated or adversarial storage requires the main log's stronger checks.
/// Duplicate records are accepted only when their validated checksums agree.
/// Missing, reordered, incompatible, and corrupt committed records are rejected.
pub struct GcRecovery {
    config: GcConfig,
    gc: Option<DurableGc>,
    seen: BTreeMap<u64, u64>,
    loading_checkpoint: bool,
    failed: bool,
}

impl GcRecovery {
    /// Construct replay with limits for future work, independent of old batches.
    pub fn new(config: GcConfig) -> Result<Self, GcError> {
        Ok(Self {
            config: config.validate()?,
            gc: None,
            seen: BTreeMap::new(),
            loading_checkpoint: false,
            failed: false,
        })
    }

    /// Replay one whole committed record with its main-log envelope identity.
    ///
    /// Any rejection invalidates this recovery session. This prevents using an
    /// earlier valid prefix after finding corruption in a committed record.
    pub fn replay_committed(
        &mut self,
        epoch: u64,
        sequence: u64,
        payload: &[u8],
    ) -> Result<(), GcError> {
        if self.failed {
            return Err(GcError::RequiresReplay);
        }
        let result = self.replay_inner(epoch, sequence, payload);
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    fn replay_inner(&mut self, epoch: u64, sequence: u64, payload: &[u8]) -> Result<(), GcError> {
        let record = decode(payload)?;
        if record.epoch != epoch || record.sequence != sequence {
            return Err(GcError::Sequence);
        }
        if let Some(gc) = &self.gc {
            if gc.epoch != epoch || gc.view != record.view {
                return Err(GcError::Sequence);
            }
        }
        if let Some(&digest) = self.seen.get(&sequence) {
            return if digest == record.checksum {
                Ok(())
            } else {
                Err(GcError::Corrupt)
            };
        }
        if self.gc.is_none() {
            if record.kind == 0 && sequence == 0 {
                self.gc = Some(DurableGc::start(epoch, record.view, self.config, 0)?);
            } else if matches!(record.kind, 2 | 3)
                && record.covered.checked_add(1) == Some(sequence)
            {
                let mut gc = DurableGc::start(epoch, record.view, self.config, 0)?;
                gc.next_sequence = sequence;
                gc.working.phase = record.phase;
                gc.working.root_cursor = record.root_cursor;
                gc.working.work = record.work;
                self.gc = Some(gc);
                self.loading_checkpoint = true;
            } else {
                return Err(GcError::Sequence);
            }
        }
        let gc = self.gc.as_mut().unwrap();
        if gc.next_sequence != sequence || sequence == u64::MAX {
            return Err(GcError::Sequence);
        }
        match record.kind {
            0 | 1 => {
                if (record.kind == 0) != (sequence == 0)
                    || self.loading_checkpoint
                    || record.phase == GcPhase::Complete
                    || gc.working.phase == GcPhase::Complete
                    || phase_byte(record.phase) < phase_byte(gc.working.phase)
                    || record.root_cursor < gc.working.root_cursor
                    || (gc.working.phase != GcPhase::Roots
                        && record.root_cursor != gc.working.root_cursor)
                    || record.work < gc.working.work
                    || (record.kind == 1 && record.work == gc.working.work)
                    || record.covered != 0
                    || record.digest != 0
                {
                    return Err(GcError::Corrupt);
                }
                for &(id, update) in &record.entries {
                    match gc.working.objects.get(&id) {
                        None if !update.discovered => return Err(GcError::Corrupt),
                        Some(old)
                            if update.discovered
                                || update.progress.cursor < old.cursor
                                || (old.complete && !update.progress.complete)
                                || (old.complete && update.progress.cursor != old.cursor)
                                || (old.root && !update.progress.root) =>
                        {
                            return Err(GcError::Corrupt);
                        }
                        _ => {}
                    }
                }
                for &(id, update) in &record.entries {
                    gc.working.install(id, update.progress);
                }
                gc.working.phase = record.phase;
                gc.working.root_cursor = record.root_cursor;
                gc.working.work = record.work;
                gc.checkpoint = None;
                if (record.phase == GcPhase::Marked && !gc.working.pending.is_empty())
                    || (record.phase == GcPhase::Marking && gc.working.pending.is_empty())
                {
                    return Err(GcError::Corrupt);
                }
            }
            2 | 3 => {
                if record.phase != gc.working.phase
                    || record.root_cursor != gc.working.root_cursor
                    || record.work != gc.working.work
                {
                    return Err(GcError::Corrupt);
                }
                if gc
                    .checkpoint
                    .as_ref()
                    .is_some_and(|c| c.covered != record.covered)
                {
                    if self.loading_checkpoint || record.covered.checked_add(1) != Some(sequence) {
                        return Err(GcError::Corrupt);
                    }
                    gc.checkpoint = None;
                }
                if gc.checkpoint.is_none() {
                    if record.covered.checked_add(1) != Some(sequence) {
                        return Err(GcError::Sequence);
                    }
                    gc.checkpoint = Some(Checkpoint {
                        covered: record.covered,
                        first: sequence,
                        last: None,
                        count: 0,
                        digest: 0,
                    });
                }
                let checkpoint = gc.checkpoint.as_mut().unwrap();
                if record.digest != checkpoint.digest {
                    return Err(GcError::Corrupt);
                }
                if record.kind == 2 {
                    if record.entries.is_empty() {
                        return Err(GcError::Corrupt);
                    }
                    for &(id, update) in &record.entries {
                        if update.discovered || checkpoint.last.is_some_and(|last| id <= last) {
                            return Err(GcError::Corrupt);
                        }
                        if self.loading_checkpoint {
                            gc.working.install(id, update.progress);
                        } else if gc.working.objects.get(&id) != Some(&update.progress) {
                            return Err(GcError::Corrupt);
                        }
                        checkpoint.last = Some(id);
                        checkpoint.count =
                            checkpoint.count.checked_add(1).ok_or(GcError::Overflow)?;
                    }
                    checkpoint.digest = chain(
                        checkpoint.digest,
                        &payload[HEADER..payload.len() - CHECKSUM],
                    );
                } else {
                    if record.count != checkpoint.count
                        || record.count != gc.working.objects.len() as u64
                        || (matches!(record.phase, GcPhase::Marked | GcPhase::Complete)
                            && !gc.working.pending.is_empty())
                        || (record.phase == GcPhase::Marking && gc.working.pending.is_empty())
                    {
                        return Err(GcError::Corrupt);
                    }
                    if matches!(record.phase, GcPhase::Marked | GcPhase::Complete) {
                        gc.evidence = Some(LivenessEvidence {
                            epoch,
                            view: gc.view,
                            first_sequence: checkpoint.first,
                            published_sequence: sequence,
                            covered_sequence: checkpoint.covered,
                            live_objects: checkpoint.count,
                        });
                        gc.working.phase = GcPhase::Complete;
                    }
                    gc.checkpoint = None;
                    self.loading_checkpoint = false;
                }
            }
            _ => return Err(GcError::Corrupt),
        }
        gc.next_sequence += 1;
        gc.started = true;
        gc.dirty = false;
        self.seen.insert(sequence, record.checksum);
        Ok(())
    }

    /// Finish replay, discarding unpublished chunks when a full log was supplied.
    ///
    /// Selecting an incomplete checkpoint without its prior log is rejected.
    /// The caller must restore protection of the same root manifest and graph
    /// before invoking `slice`; replay itself performs no graph reads.
    pub fn finish(self, now: u64) -> Result<DurableGc, GcError> {
        if self.failed {
            return Err(GcError::RequiresReplay);
        }
        if self.loading_checkpoint {
            return Err(GcError::Incomplete);
        }
        let mut gc = self.gc.ok_or(GcError::Incomplete)?;
        gc.committed.phase = gc.working.phase;
        gc.committed.root_cursor = gc.working.root_cursor;
        gc.committed.work = gc.working.work;
        for (&id, &progress) in &gc.working.objects {
            gc.committed.install(id, progress);
        }
        gc.since = now;
        gc.checkpoint = None;
        Ok(gc)
    }
}
