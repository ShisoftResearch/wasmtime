//! Durable tracing of a fixed, quiescent persistent graph: the types shared
//! by the tracers.
//!
//! This file holds the graph cut (`GcView`), the graph a tracer reads
//! (`GcGraph`, `ScanRead`, `ReadBudget`), slice budgets, phases and reports,
//! and the errors. The runtime tracer is the paged collector
//! (`paged::PagedDurableGc`, with `page_store`). The DGC1 tracer and its
//! replay (`DurableGc`, `GcRecovery`) are in `durable_gc/oracle.rs`, which is
//! `#[cfg(test)]`: the test oracle of the paged collector.
//!
//! The caller retains the graph, root cut, and identity generation until a
//! cycle completes or is abandoned. No tracer here serializes heap objects,
//! reclaims storage, or opens a separate journal.

use core::fmt;

pub(crate) mod cleaner;
pub(crate) mod context;
pub mod page_store;
pub mod paged;
#[cfg(feature = "transaction-gc-reference")]
pub(crate) mod reference;
// The DGC1 tracer and replay: the test oracle of the paged collector.
#[cfg(test)]
mod oracle;
#[cfg(test)]
use oracle::*;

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
    #[cfg(test)]
    InvalidConfig,
    /// The collector is stopped until rebuilt from committed records.
    RequiresReplay,
    /// The graph callback exceeded its budget or returned an invalid cursor.
    GraphContract,
    /// Buffered work must be flushed first.
    NeedsFlush,
    /// A checkpoint is being built and freezes the committed frontier.
    #[cfg(test)]
    CheckpointActive,
    /// A sequence, cursor, or work counter cannot advance without overflowing.
    Overflow,
    /// A committed payload is malformed, inconsistent, or has a bad checksum.
    #[cfg(test)]
    Corrupt,
    /// The payload schema version is unsupported.
    #[cfg(test)]
    SchemaVersion,
    /// A committed sequence is missing, reordered, or belongs to another epoch.
    #[cfg(test)]
    Sequence,
    /// Recovery has no published cycle or has an incomplete selected checkpoint.
    #[cfg(test)]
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

impl<E: fmt::Display> fmt::Display for SliceError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protocol(error) => error.fmt(f),
            Self::Graph(error) => write!(f, "durable GC graph: {error}"),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> core::error::Error for SliceError<E> {}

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

#[cfg(test)]
#[path = "durable_gc/tests.rs"]
mod tests;
