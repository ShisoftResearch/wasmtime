//! Derived cross-component facts of in-place homes over either addressing
//! mode (`docs/shisoft/2026-11-20-inplace-offset-design.md` §5.4).
//!
//! Each constant combines facts the logging scheme and the addressing state
//! about themselves; shared code reads these constants instead of feature
//! combinations. Each is pinned below to the feature expression it stands
//! for, in every build. For Zero logging every constant either is false or
//! keeps the value its consumer had before (so Zero code is unchanged).

use crate::runtime::transaction::addressing::{
    Addressing, GcRecordFormat, SelectedAddressing, SelectedGcFormat,
};
use crate::runtime::transaction::logging::{LoggingScheme, SelectedLoggingScheme};

const IN_PLACE_OBJECTS: bool = <SelectedLoggingScheme as LoggingScheme>::IN_PLACE_OBJECTS;

/// Every object version is an immutable durable record that references
/// name: the addressing keeps out-of-place versions as records (offsets: a
/// word names a record) and the scheme publishes every version out of place
/// (Zero), so a published record never changes and the version it replaces
/// stays a record. In-place schemes overwrite homes and keep history in the
/// version store instead; the object table's words name identities.
///
/// Two consequences, each read where it applies:
///
/// - MVCC snapshots read superseded records, so reclaiming one can take a
///   version from a snapshot: `gc_step::RECLAIM_NEEDS_QUIESCENCE`.
/// - The offset read fast paths may cache record bytes across commits
///   (`state/direct_mutator.rs`, `state/direct_chain_read.rs`,
///   `addressing/offset.rs`); with it false every read takes the checked
///   path.
///
/// These were two constants of the same expression until 2026-11-27
/// (`IMMUTABLE_VERSION_RECORDS`, `IMMUTABLE_VERSION_RECORDS`): one fact, so one
/// name. A mode for which the two consequences part (say, immutable records
/// whose superseded versions are not kept) would split it.
pub(crate) const IMMUTABLE_VERSION_RECORDS: bool =
    <SelectedAddressing as Addressing>::OUT_OF_PLACE_HISTORY_IN_RECORDS && !IN_PLACE_OBJECTS;

/// In-place homes must not silently fall back to out-of-place publications on
/// a log that cannot overwrite in place: under an addressing that keeps
/// out-of-place versions as chain records (offsets), such a version would
/// become a chain successor, which in-place homes never create (design D1).
pub(crate) const HOMES_NEED_IN_PLACE_LOG: bool =
    IN_PLACE_OBJECTS && <SelectedAddressing as Addressing>::OUT_OF_PLACE_HISTORY_IN_RECORDS;

/// The in-place postmark's compaction step may run: it moves homes by copying
/// them, which only a mode that can copy survivors while references stay valid
/// (`GC_COPIES_SURVIVORS`, the object table: references are identities)
/// allows. Offsets move homes only in the moving epoch.
pub(crate) const IN_PLACE_COMPACTION: bool =
    IN_PLACE_OBJECTS && <SelectedGcFormat as GcRecordFormat>::GC_COPIES_SURVIVORS;

/// The post-mark control capture runs: Zero's capture is its recovery
/// baseline (`GC_CONTROL_CAPTURE`), and a mode whose seal carries chain
/// members (`GC_CHAIN_MEMBERS`, offsets) needs the capture's topology seal
/// before dead bodies retire, so it runs there under in-place homes too (with
/// in-place witnesses, never copies: offsets do not copy survivors). An
/// object-table store with in-place homes runs no capture: it reclaims whole
/// dead chunks and compacts in one quiescent step.
pub(crate) const CONTROL_CAPTURE_RUNS: bool =
    <SelectedLoggingScheme as LoggingScheme>::GC_CONTROL_CAPTURE
        || <SelectedGcFormat as GcRecordFormat>::GC_CHAIN_MEMBERS;

/// GC proofs (witnesses, chain members, moving carriers) may certify a
/// record's payload bytes: no record a proof names is overwritten in place
/// afterwards. Only in-place homes under a control capture (offsets) are
/// certified and then overwritten; there a proof certifies the record frame.
/// Object-table in-place stores run no capture and certify no home.
pub(crate) const GC_CERTIFIES_PAYLOAD: bool = !(IN_PLACE_OBJECTS && CONTROL_CAPTURE_RUNS);

/// The offset moving epoch must find the home version store drained and every
/// image body retired before it rewrites references.
pub(crate) const MOVE_NEEDS_DRAINED_HOMES: bool =
    IN_PLACE_OBJECTS && <SelectedGcFormat as GcRecordFormat>::GC_MOVING_EPOCH;

// Pins: each constant equals the feature expression it stands for.
const IN_PLACE_FEATURES: bool = cfg!(any(
    feature = "transaction-logging-undo",
    feature = "transaction-logging-redo"
));
const OFFSET_FEATURE: bool = cfg!(feature = "transaction-address-offset");
const _: () = assert!(IN_PLACE_OBJECTS == IN_PLACE_FEATURES);
const _: () = assert!(IMMUTABLE_VERSION_RECORDS == (OFFSET_FEATURE && !IN_PLACE_FEATURES));
const _: () = assert!(HOMES_NEED_IN_PLACE_LOG == (OFFSET_FEATURE && IN_PLACE_FEATURES));
const _: () = assert!(IN_PLACE_COMPACTION == (!OFFSET_FEATURE && IN_PLACE_FEATURES));
const _: () = assert!(CONTROL_CAPTURE_RUNS == (OFFSET_FEATURE || !IN_PLACE_FEATURES));
const _: () = assert!(GC_CERTIFIES_PAYLOAD == !(IN_PLACE_FEATURES && OFFSET_FEATURE));
const _: () = assert!(
    MOVE_NEEDS_DRAINED_HOMES
        == (IN_PLACE_FEATURES && cfg!(feature = "transaction-gc-offset-moving"))
);
