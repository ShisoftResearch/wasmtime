//! Durability logging schemes.
//!
//! One *primary* scheme is compiled into the library. Object storage defines
//! it, and transactional linear memory follows it:
//!
//! | Primary | Objects | Linear memory | Commit point |
//! |---|---|---|---|
//! | `Zero` (default) | out-of-place versions: the data is the log | undo, in place | commit bit on the transaction's last log entry |
//! | `Undo` | in-place homes, before-images logged | undo, in place | the Undo commit sequence |
//! | `Redo` | in-place homes, after-images logged | redo, installed after commit | the Redo commit sequence |
//!
//! Under `Zero`, linear memory keeps the undo path it has always used, so the
//! commit bit on the last entry commits objects and memory together. Under
//! `Undo` and `Redo` both domains use that scheme's own commit sequence, so a
//! transaction never mixes commit mechanisms.
//!
//! Each scheme owns its commit sequence through the same three steps:
//!
//! | Scheme | `prepare` (before the commit point) | `commit` | `finish` (after it) |
//! |---|---|---|---|
//! | Zero | write all data records, make them durable, write one log entry per record | set the commit bit on the last entry | update the object table |
//! | Undo | log before-images and make them durable, then write homes in place and make them durable | mark the transaction committed | retire the before-images |
//! | Redo | log after-images and make them durable | mark the transaction committed | install the homes, make them durable, retire the after-images |
//!
//! Each scheme is a type implementing [`LoggingScheme`]; the build selects one
//! through [`SelectedLoggingScheme`], as it selects the concurrency-control
//! policy, so every call is statically dispatched. The public
//! [`TransactionLoggingScheme`] enum names a scheme for manifests, build
//! reports and errors; its methods delegate to the scheme types.
//!
//! See `docs/shisoft/2026-11-14-logging-scheme-interface-design.md`.

use super::{
    ConcurrencyControl, TransactionAddressingMode, TransactionBuildComponents,
    TransactionPersistentCollector, TransactionVisibilityMode,
};
use crate::prelude::*;

#[cfg(all(
    feature = "transaction-logging-undo",
    feature = "transaction-logging-redo"
))]
compile_error!(
    "select at most one primary logging scheme: transaction-logging-undo or transaction-logging-redo"
);

/// A durability logging scheme. Its constants describe where object and
/// linear-memory data lives and which commit sequence it owns; the hooks are
/// the scheme-specific steps of that sequence. The commit point itself (the
/// commit bit on the transaction's last log entry) and recovery are shared, so
/// a transaction never mixes commit mechanisms.
pub(crate) trait LoggingScheme: 'static {
    /// Public identity: manifests, build reports and errors.
    const KIND: TransactionLoggingScheme;
    /// Benchmark and report label.
    const NAME: &'static str;
    /// Code stored in bits 4-5 of the checked manifest's recovery-format byte.
    /// Zero is 0, so every manifest written before the schemes existed reads
    /// as Zero.
    const MANIFEST_BITS: u8;
    /// Objects live in mutable in-place homes.
    const IN_PLACE_OBJECTS: bool;
    /// Homes (objects and linear memory) are written after the commit point
    /// (Redo) rather than before it (Undo, and Zero, whose linear memory uses
    /// undo).
    const HOMES_AFTER_COMMIT: bool;
    /// This build decodes the Redo block kind, log entry role and data role.
    const ACCEPTS_REDO_RECORDS: bool;
    /// Committed image logs may be retired only behind the version floors,
    /// because the homes were written before the commit point.
    const IMAGE_RETIREMENT_NEEDS_FLOORS: bool = !Self::HOMES_AFTER_COMMIT;
    /// Persistent GC may copy live objects under certificates (control
    /// capture, the mixed-chunk cleaner). A copy certificate checksums bytes
    /// that later in-place writes change, so in-place homes never allow it.
    const CERTIFIED_COPY_ALLOWED: bool = !Self::IN_PLACE_OBJECTS;
    /// The only persistent collector this scheme supports, if it is restricted.
    const REQUIRED_COLLECTOR: Option<TransactionPersistentCollector> = None;

    /// Reject build and collector choices this scheme does not support, with
    /// the reason.
    fn validate_components(
        build: TransactionBuildComponents,
        collector: Option<TransactionPersistentCollector>,
    ) -> Result<()>;
}

/// Objects as out-of-place versions ("the data is the log"); linear memory
/// uses undo. The default scheme.
pub(crate) struct ZeroLogging;
/// In-place homes; before-images are logged and the homes written before the
/// commit point.
pub(crate) struct UndoLogging;
/// In-place homes; after-images are logged and the homes installed after the
/// commit point.
pub(crate) struct RedoLogging;

impl LoggingScheme for ZeroLogging {
    const KIND: TransactionLoggingScheme = TransactionLoggingScheme::Zero;
    const NAME: &'static str = "zero";
    const MANIFEST_BITS: u8 = 0;
    const IN_PLACE_OBJECTS: bool = false;
    const HOMES_AFTER_COMMIT: bool = false;
    const ACCEPTS_REDO_RECORDS: bool = false;

    /// Zero supports everything it supported before the schemes existed.
    fn validate_components(
        _build: TransactionBuildComponents,
        _collector: Option<TransactionPersistentCollector>,
    ) -> Result<()> {
        Ok(())
    }
}

impl LoggingScheme for UndoLogging {
    const KIND: TransactionLoggingScheme = TransactionLoggingScheme::Undo;
    const NAME: &'static str = "undo";
    const MANIFEST_BITS: u8 = 1 << 4;
    const IN_PLACE_OBJECTS: bool = true;
    const HOMES_AFTER_COMMIT: bool = false;
    const ACCEPTS_REDO_RECORDS: bool = false;
    const REQUIRED_COLLECTOR: Option<TransactionPersistentCollector> =
        Some(TransactionPersistentCollector::Reference);

    fn validate_components(
        build: TransactionBuildComponents,
        collector: Option<TransactionPersistentCollector>,
    ) -> Result<()> {
        validate_in_place_components::<Self>(build, collector)
    }
}

impl LoggingScheme for RedoLogging {
    const KIND: TransactionLoggingScheme = TransactionLoggingScheme::Redo;
    const NAME: &'static str = "redo";
    const MANIFEST_BITS: u8 = 2 << 4;
    const IN_PLACE_OBJECTS: bool = true;
    const HOMES_AFTER_COMMIT: bool = true;
    const ACCEPTS_REDO_RECORDS: bool = true;
    const REQUIRED_COLLECTOR: Option<TransactionPersistentCollector> =
        Some(TransactionPersistentCollector::Reference);

    fn validate_components(
        build: TransactionBuildComponents,
        collector: Option<TransactionPersistentCollector>,
    ) -> Result<()> {
        validate_in_place_components::<Self>(build, collector)
    }
}

/// The scheme compiled into this library.
#[cfg(feature = "transaction-logging-undo")]
pub(crate) type SelectedLoggingScheme = UndoLogging;
/// The scheme compiled into this library.
#[cfg(feature = "transaction-logging-redo")]
pub(crate) type SelectedLoggingScheme = RedoLogging;
/// The scheme compiled into this library.
#[cfg(not(any(
    feature = "transaction-logging-undo",
    feature = "transaction-logging-redo"
)))]
pub(crate) type SelectedLoggingScheme = ZeroLogging;

/// The primary durability logging scheme, selected when building Wasmtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum TransactionLoggingScheme {
    /// Objects are written out of place as new versions, so the data records
    /// are the log; linear memory uses undo. One commit bit on the last log
    /// entry commits the transaction.
    Zero,
    /// Before-images are logged, homes are overwritten in place before the
    /// commit point, and recovery rolls back uncommitted transactions.
    Undo,
    /// After-images are logged, the transaction commits, then homes are
    /// installed; recovery replays committed transactions.
    Redo,
}

impl Default for TransactionLoggingScheme {
    fn default() -> Self {
        Self::compiled()
    }
}

impl TransactionLoggingScheme {
    /// The scheme compiled into this library.
    pub const fn compiled() -> Self {
        <SelectedLoggingScheme as LoggingScheme>::KIND
    }

    /// [`LoggingScheme::IN_PLACE_OBJECTS`] of this scheme.
    pub(crate) const fn in_place_objects(self) -> bool {
        match self {
            Self::Zero => ZeroLogging::IN_PLACE_OBJECTS,
            Self::Undo => UndoLogging::IN_PLACE_OBJECTS,
            Self::Redo => RedoLogging::IN_PLACE_OBJECTS,
        }
    }

    /// [`LoggingScheme::HOMES_AFTER_COMMIT`] of this scheme.
    pub(crate) const fn memory_homes_after_commit(self) -> bool {
        match self {
            Self::Zero => ZeroLogging::HOMES_AFTER_COMMIT,
            Self::Undo => UndoLogging::HOMES_AFTER_COMMIT,
            Self::Redo => RedoLogging::HOMES_AFTER_COMMIT,
        }
    }

    /// [`LoggingScheme::MANIFEST_BITS`] of this scheme.
    pub(crate) const fn manifest_bits(self) -> u8 {
        match self {
            Self::Zero => ZeroLogging::MANIFEST_BITS,
            Self::Undo => UndoLogging::MANIFEST_BITS,
            Self::Redo => RedoLogging::MANIFEST_BITS,
        }
    }

    /// Mask of the manifest bits owned by the logging scheme.
    pub(crate) const MANIFEST_MASK: u8 = 0b0011_0000;

    pub(crate) fn from_manifest_bits(byte: u8) -> Result<Self> {
        match byte & Self::MANIFEST_MASK {
            0 => Ok(Self::Zero),
            0b0001_0000 => Ok(Self::Undo),
            0b0010_0000 => Ok(Self::Redo),
            _ => bail!("unknown persistent logging scheme code in manifest byte {byte:#04x}"),
        }
    }

    /// [`LoggingScheme::validate_components`] of this scheme.
    pub(crate) fn validate_components(
        self,
        build: TransactionBuildComponents,
        collector: Option<TransactionPersistentCollector>,
    ) -> Result<()> {
        match self {
            Self::Zero => ZeroLogging::validate_components(build, collector),
            Self::Undo => UndoLogging::validate_components(build, collector),
            Self::Redo => RedoLogging::validate_components(build, collector),
        }
    }
}

/// In-place homes (Undo, Redo) are restricted in this first version:
/// - single-version visibility: MVCC readers need the old versions an
///   in-place write destroys (the undo log as a version store is future
///   work);
/// - object-table addressing: direct offsets keep version chains;
/// - lock-based concurrency control: optimistic and timestamp policies read
///   object bytes without excluding a committer, so they could observe a
///   home mid-commit;
/// - the reference collector, which never overlaps a transaction.
fn validate_in_place_components<S: LoggingScheme>(
    build: TransactionBuildComponents,
    collector: Option<TransactionPersistentCollector>,
) -> Result<()> {
    let scheme = S::KIND;
    ensure!(
        build.visibility == TransactionVisibilityMode::SingleVersion,
        "{scheme:?} logging requires single-version visibility; MVCC is not supported with in-place object homes"
    );
    ensure!(
        build.addressing == TransactionAddressingMode::ObjectTable,
        "{scheme:?} logging requires object-table addressing"
    );
    ensure!(
        !matches!(
            build.concurrency_control,
            ConcurrencyControl::OptimisticValidation | ConcurrencyControl::TimestampOrdering
        ),
        "{scheme:?} logging requires a lock-based concurrency control policy, not {:?}",
        build.concurrency_control
    );
    if let (Some(collector), Some(required)) = (collector, S::REQUIRED_COLLECTOR) {
        ensure!(
            collector == required,
            "{scheme:?} logging requires the reference persistent collector, not {collector:?}"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
