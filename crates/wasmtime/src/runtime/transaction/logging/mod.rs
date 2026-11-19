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
use super::object_table::{ObjectHomeUpdate, ObjectTable};
use super::persist::{
    PendingCommitLogEntry, PendingGranuleRedo, PendingGranuleUndo, PendingPublication,
};
use super::state::TransactionState;
use crate::prelude::*;
use crate::runtime::vm::TMemory;

#[cfg(all(
    feature = "transaction-logging-undo",
    feature = "transaction-logging-redo"
))]
compile_error!(
    "select at most one primary logging scheme: transaction-logging-undo or transaction-logging-redo"
);

/// The store that keeps the versions an in-place home overwrites, so that a
/// reader can still see an older version of an object.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VersionStoreKind {
    /// No store: the homes are not overwritten in place, or nothing reads
    /// older versions of them.
    None,
    /// Before-images: an overwritten home keeps its old bytes until no
    /// snapshot needs them (Undo).
    PreImage,
    /// Delayed install: committed after-images wait in the store until they
    /// are installed into the home (Redo).
    DelayedInstall,
}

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
    /// The store for versions an in-place home overwrites: the GC marker's E
    /// view, and (pre-images only) MVCC snapshot reads.
    const VERSION_STORE: VersionStoreKind;
    /// The persistent collectors this scheme supports. A collector outside
    /// this list is rejected when the components are validated.
    const ALLOWED_COLLECTORS: &'static [TransactionPersistentCollector];
    /// The collector this scheme selects when none is configured. `None` takes
    /// the build's feature-derived default. Only a default: any collector in
    /// `ALLOWED_COLLECTORS` may be configured explicitly.
    const DEFAULT_COLLECTOR: Option<TransactionPersistentCollector> = None;
    /// The home version store reproduces the E version of every in-place home
    /// for a marker that runs while transactions commit (Undo: pre-images
    /// registered before each overwrite). Interleaved marking over in-place
    /// homes needs it; without it the marker would read homes that later
    /// commits overwrite. Redo sets it with its delayed install (step 5).
    const GC_E_VIEW_FROM_STORE: bool = false;

    /// Reject build and collector choices this scheme does not support, with
    /// the reason.
    fn validate_components(
        build: TransactionBuildComponents,
        collector: Option<TransactionPersistentCollector>,
    ) -> Result<()>;

    // ---- prepare: before the commit point --------------------------------

    /// Stage the transaction's changed objects: new-version publications
    /// (Zero), or in-place home updates (Undo, Redo). Logs that cannot
    /// overwrite in place (volatile, multi-region) fall back to publications.
    fn stage_object_payloads(
        state: &mut TransactionState,
        object_table: &mut ObjectTable,
        publications: &mut Vec<PendingPublication>,
        home_updates: &mut Vec<ObjectHomeUpdate>,
    ) -> Result<()>;

    /// Log one in-place home's image: the bytes it holds now (Undo) or the
    /// bytes it will hold (Redo). `version` comes from the object image clock.
    fn publish_object_image(
        state: &mut TransactionState,
        stream_id: u32,
        txid: u32,
        update: &ObjectHomeUpdate,
        version: u32,
    ) -> Result<PendingCommitLogEntry>;

    /// The image logged for one linear-memory granule: an undo before-image
    /// (Zero, Undo) or a redo after-image (Redo).
    type TMemoryImage;

    /// Build the image for one staged granule of `tmemory`.
    fn prepare_tmemory_image(
        tmemory: &TMemory,
        owner_instance: Option<u32>,
        memory_index: u32,
        granule_index: u64,
        bytes: &[u8],
    ) -> Result<Self::TMemoryImage>;

    /// Log one granule image before the commit point.
    fn publish_tmemory_image(
        state: &mut TransactionState,
        stream_id: u32,
        txid: u32,
        image: &Self::TMemoryImage,
    ) -> Result<PendingCommitLogEntry>;
}

/// Undo images (Zero's linear memory, and Undo): the bytes a home holds now.
fn undo_object_image(update: &ObjectHomeUpdate, version: u32) -> PendingGranuleUndo {
    PendingGranuleUndo {
        logical_id: update.logical_id,
        version,
        kind: update.kind,
        type_info: update.type_layout_id,
        old_granule_bytes: update.before.clone(),
    }
}

/// Redo images: the bytes a home will hold once installed.
fn redo_object_image(update: &ObjectHomeUpdate, version: u32) -> PendingGranuleRedo {
    PendingGranuleRedo {
        logical_id: update.logical_id,
        version,
        kind: update.kind,
        type_info: update.type_layout_id,
        new_granule_bytes: update.after.clone(),
    }
}

/// The prepare hooks of a scheme that logs undo before-images (Zero's linear
/// memory, Undo's objects and linear memory).
macro_rules! undo_image_hooks {
    () => {
        type TMemoryImage = PendingGranuleUndo;

        fn publish_object_image(
            state: &mut TransactionState,
            stream_id: u32,
            txid: u32,
            update: &ObjectHomeUpdate,
            version: u32,
        ) -> Result<PendingCommitLogEntry> {
            state.publish_tmemory_undo_before_in_place_write(
                stream_id,
                txid,
                &undo_object_image(update, version),
            )
        }

        fn prepare_tmemory_image(
            tmemory: &TMemory,
            owner_instance: Option<u32>,
            memory_index: u32,
            granule_index: u64,
            bytes: &[u8],
        ) -> Result<PendingGranuleUndo> {
            tmemory.prepare_tmemory_undo_record(owner_instance, memory_index, granule_index, bytes)
        }

        fn publish_tmemory_image(
            state: &mut TransactionState,
            stream_id: u32,
            txid: u32,
            image: &PendingGranuleUndo,
        ) -> Result<PendingCommitLogEntry> {
            state.publish_tmemory_undo_before_in_place_write(stream_id, txid, image)
        }
    };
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
    const VERSION_STORE: VersionStoreKind = VersionStoreKind::None;
    const ALLOWED_COLLECTORS: &'static [TransactionPersistentCollector] = &[
        TransactionPersistentCollector::Reference,
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ];

    /// Zero supports everything it supported before the schemes existed.
    fn validate_components(
        _build: TransactionBuildComponents,
        _collector: Option<TransactionPersistentCollector>,
    ) -> Result<()> {
        Ok(())
    }

    fn stage_object_payloads(
        state: &mut TransactionState,
        object_table: &mut ObjectTable,
        publications: &mut Vec<PendingPublication>,
        _home_updates: &mut Vec<ObjectHomeUpdate>,
    ) -> Result<()> {
        state.commit_object_payloads_into(object_table, publications)?;
        Ok(())
    }

    // Zero has no in-place object homes, so `publish_object_image` is never
    // reached; it shares the undo path its linear memory uses.
    undo_image_hooks!();
}

impl LoggingScheme for UndoLogging {
    const KIND: TransactionLoggingScheme = TransactionLoggingScheme::Undo;
    const NAME: &'static str = "undo";
    const MANIFEST_BITS: u8 = 1 << 4;
    const IN_PLACE_OBJECTS: bool = true;
    const HOMES_AFTER_COMMIT: bool = false;
    const ACCEPTS_REDO_RECORDS: bool = false;
    const VERSION_STORE: VersionStoreKind = VersionStoreKind::PreImage;
    const ALLOWED_COLLECTORS: &'static [TransactionPersistentCollector] = &[
        TransactionPersistentCollector::Reference,
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ];
    const DEFAULT_COLLECTOR: Option<TransactionPersistentCollector> =
        Some(TransactionPersistentCollector::Reference);
    const GC_E_VIEW_FROM_STORE: bool = true;

    fn validate_components(
        build: TransactionBuildComponents,
        collector: Option<TransactionPersistentCollector>,
    ) -> Result<()> {
        validate_in_place_components::<Self>(build, collector)
    }

    fn stage_object_payloads(
        state: &mut TransactionState,
        object_table: &mut ObjectTable,
        publications: &mut Vec<PendingPublication>,
        home_updates: &mut Vec<ObjectHomeUpdate>,
    ) -> Result<()> {
        state.commit_object_payloads_into_with_homes(object_table, publications, home_updates)?;
        Ok(())
    }

    undo_image_hooks!();
}

impl LoggingScheme for RedoLogging {
    const KIND: TransactionLoggingScheme = TransactionLoggingScheme::Redo;
    const NAME: &'static str = "redo";
    const MANIFEST_BITS: u8 = 2 << 4;
    const IN_PLACE_OBJECTS: bool = true;
    const HOMES_AFTER_COMMIT: bool = true;
    const ACCEPTS_REDO_RECORDS: bool = true;
    const VERSION_STORE: VersionStoreKind = VersionStoreKind::DelayedInstall;
    const ALLOWED_COLLECTORS: &'static [TransactionPersistentCollector] = &[
        TransactionPersistentCollector::Reference,
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ];
    const DEFAULT_COLLECTOR: Option<TransactionPersistentCollector> =
        Some(TransactionPersistentCollector::Reference);
    // The marker reads `read_bytes(id, E)`: an image committed before E that a
    // pin kept out of the home is part of the E version.
    const GC_E_VIEW_FROM_STORE: bool = true;

    fn validate_components(
        build: TransactionBuildComponents,
        collector: Option<TransactionPersistentCollector>,
    ) -> Result<()> {
        validate_in_place_components::<Self>(build, collector)
    }

    fn stage_object_payloads(
        state: &mut TransactionState,
        object_table: &mut ObjectTable,
        publications: &mut Vec<PendingPublication>,
        home_updates: &mut Vec<ObjectHomeUpdate>,
    ) -> Result<()> {
        state.commit_object_payloads_into_with_homes(object_table, publications, home_updates)?;
        Ok(())
    }

    type TMemoryImage = PendingGranuleRedo;

    fn publish_object_image(
        state: &mut TransactionState,
        stream_id: u32,
        txid: u32,
        update: &ObjectHomeUpdate,
        version: u32,
    ) -> Result<PendingCommitLogEntry> {
        state.publish_tmemory_redo_before_commit(stream_id, txid, &redo_object_image(update, version))
    }

    fn prepare_tmemory_image(
        tmemory: &TMemory,
        owner_instance: Option<u32>,
        memory_index: u32,
        granule_index: u64,
        bytes: &[u8],
    ) -> Result<PendingGranuleRedo> {
        tmemory.prepare_tmemory_redo_record(owner_instance, memory_index, granule_index, bytes)
    }

    fn publish_tmemory_image(
        state: &mut TransactionState,
        stream_id: u32,
        txid: u32,
        image: &PendingGranuleRedo,
    ) -> Result<PendingCommitLogEntry> {
        state.publish_tmemory_redo_before_commit(stream_id, txid, image)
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

/// In-place homes (Undo, Redo) are restricted as follows:
/// - MVCC visibility only with a pre-image version store (Undo): an MVCC
///   snapshot reads old versions of an in-place object from the RAM
///   pre-images, InnoDB style, and the home holds the newest committed or
///   pending version. Redo + MVCC needs its delayed install gated by the
///   snapshot horizon (step 6b) and stays rejected;
/// - object-table addressing: direct offsets keep version chains;
/// - lock-based concurrency control: optimistic and timestamp policies read
///   object bytes without excluding a committer, so they could observe a
///   home mid-commit. Under MVCC persistent object reads do not enter the
///   policy (they read their snapshot through the version store), but the
///   per-object commit order must still equal the MVCC stamp order (R10),
///   which this build shows only for policies that hold write ownership
///   until the certification permit is released after publish;
/// - the schemes' `ALLOWED_COLLECTORS`: the reference collector, and the
///   concurrent collectors, whose marker reads the E version through the
///   home version store.
fn validate_in_place_components<S: LoggingScheme>(
    build: TransactionBuildComponents,
    collector: Option<TransactionPersistentCollector>,
) -> Result<()> {
    let scheme = S::KIND;
    ensure!(
        build.visibility == TransactionVisibilityMode::SingleVersion
            || S::VERSION_STORE == VersionStoreKind::PreImage,
        "{scheme:?} logging requires single-version visibility; MVCC with in-place object homes needs a pre-image version store (Undo)"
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
    if let Some(collector) = collector {
        ensure!(
            S::ALLOWED_COLLECTORS.contains(&collector),
            "{scheme:?} logging does not support the {collector:?} persistent collector (allowed: {:?})",
            S::ALLOWED_COLLECTORS
        );
    }
    Ok(())
}

/// Interleaved marking admits transactions between marking increments. Over
/// in-place homes (which a later commit overwrites) it is sound only when the
/// scheme's version store reproduces the E version for the marker.
pub(crate) fn validate_interleaving<S: LoggingScheme>(interleave: bool) -> Result<()> {
    ensure!(
        !interleave || !S::IN_PLACE_OBJECTS || S::GC_E_VIEW_FROM_STORE,
        "{:?} logging has no home version store that reproduces E: interleave_transactions is unsupported",
        S::KIND
    );
    Ok(())
}

#[cfg(test)]
mod tests;
