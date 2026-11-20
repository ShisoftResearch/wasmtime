//! Derived cross-component facts of in-place homes over either addressing
//! mode (`docs/shisoft/2026-11-20-inplace-offset-design.md` §5.4).
//!
//! Each constant combines facts the logging scheme and the addressing state
//! about themselves; shared code reads these constants instead of feature
//! combinations. Each is pinned below to the feature expression it stands
//! for, in every build. For Zero logging every constant either is false or
//! keeps the value its consumer had before (so Zero code is unchanged).

use crate::runtime::transaction::addressing::{Addressing, SelectedAddressing};
use crate::runtime::transaction::logging::{LoggingScheme, SelectedLoggingScheme};

const IN_PLACE_OBJECTS: bool = <SelectedLoggingScheme as LoggingScheme>::IN_PLACE_OBJECTS;

/// MVCC snapshots read superseded durable records: the addressing keeps
/// out-of-place versions as records (offsets) and the scheme publishes
/// versions out of place (Zero). In-place schemes keep history in the version
/// store instead. Read by `gc_step::RECLAIM_NEEDS_QUIESCENCE`.
pub(crate) const SNAPSHOT_HISTORY_IN_RECORDS: bool =
    <SelectedAddressing as Addressing>::OUT_OF_PLACE_HISTORY_IN_RECORDS && !IN_PLACE_OBJECTS;

/// The in-place postmark's compaction step may run: it moves homes, which
/// only identity-resolved references can follow. Offsets move homes only in
/// the moving epoch.
pub(crate) const IN_PLACE_COMPACTION: bool =
    IN_PLACE_OBJECTS && <SelectedAddressing as Addressing>::HOMES_RELOCATE_BY_IDENTITY;

/// The post-mark control capture runs: Zero's capture is its recovery
/// baseline, and an addressing that witnesses survivors where they lie
/// (offsets) needs the capture's topology seal before dead bodies retire.
/// Only a copying capture (object table) is excluded for in-place homes.
pub(crate) const CONTROL_CAPTURE_RUNS: bool =
    <SelectedLoggingScheme as LoggingScheme>::GC_CONTROL_CAPTURE
        || <SelectedAddressing as Addressing>::GC_WITNESSES_SURVIVORS;

/// GC witnesses and moving carriers may certify a record's payload bytes:
/// nothing overwrites a published record in place.
pub(crate) const GC_CERTIFIES_PAYLOAD: bool =
    <SelectedLoggingScheme as LoggingScheme>::CERTIFIED_COPY_ALLOWED;

/// The offset read fast paths may cache record bytes across commits: a
/// record never changes once published.
pub(crate) const OFFSET_CACHED_READS: bool =
    <SelectedAddressing as Addressing>::OUT_OF_PLACE_HISTORY_IN_RECORDS && !IN_PLACE_OBJECTS;

/// The offset moving epoch must find the home version store drained and every
/// image body retired before it rewrites references.
pub(crate) const MOVE_NEEDS_DRAINED_HOMES: bool =
    IN_PLACE_OBJECTS && <SelectedAddressing as Addressing>::GC_MOVING_EPOCH;

// Pins: each constant equals the feature expression it stands for.
const IN_PLACE_FEATURES: bool = cfg!(any(
    feature = "transaction-logging-undo",
    feature = "transaction-logging-redo"
));
const OFFSET_FEATURE: bool = cfg!(feature = "transaction-address-offset");
const _: () = assert!(IN_PLACE_OBJECTS == IN_PLACE_FEATURES);
const _: () = assert!(SNAPSHOT_HISTORY_IN_RECORDS == (OFFSET_FEATURE && !IN_PLACE_FEATURES));
const _: () = assert!(IN_PLACE_COMPACTION == (!OFFSET_FEATURE && IN_PLACE_FEATURES));
const _: () = assert!(CONTROL_CAPTURE_RUNS == (OFFSET_FEATURE || !IN_PLACE_FEATURES));
const _: () = assert!(GC_CERTIFIES_PAYLOAD == !IN_PLACE_FEATURES);
const _: () = assert!(OFFSET_CACHED_READS == (OFFSET_FEATURE && !IN_PLACE_FEATURES));
const _: () = assert!(
    MOVE_NEEDS_DRAINED_HOMES
        == (IN_PLACE_FEATURES && cfg!(feature = "transaction-gc-offset-moving"))
);
