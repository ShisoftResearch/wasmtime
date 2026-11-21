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

use super::object_table::{ObjectHomeUpdate, ObjectTable};
use super::persist::{
    DurableDataStream, PendingCommitLogEntry, PendingGranuleRedo, PendingGranuleUndo,
    PendingPublication,
};
use super::state::TransactionState;
use crate::prelude::*;
use super::version_store::{
    DelayedInstallStore, NoVersionStore, PreImageStore, VersionStore, VersionStoreKind,
};
use crate::runtime::vm::TMemory;

// At most one primary logging feature is enforced by `build.rs`
// (`check_transaction_component_selection`).

/// A durability logging scheme. Its constants describe where object and
/// linear-memory data lives and which commit sequence it owns; the hooks are
/// the scheme-specific steps of that sequence. The commit point itself (the
/// commit bit on the transaction's last log entry) and recovery are shared, so
/// a transaction never mixes commit mechanisms.
///
/// # Implementing
///
/// Provide a unit type with a `TransactionLoggingScheme` variant (`KIND`) and
/// its `const fn` mirrors (`in_place_objects`, `gc_control_capture`,
/// `homes_after_commit`, `manifest_bits`, `version_store`); a free
/// `MANIFEST_BITS` code, also accepted by `from_manifest_bits`; a `NAME`; the
/// stated facts (`IN_PLACE_OBJECTS`, `HOMES_AFTER_COMMIT`,
/// `ACCEPTS_REDO_RECORDS`), overriding a derived one only where it really
/// differs; a [`VersionStore`] (`NoVersionStore` if homes are never
/// overwritten); and the prepare hooks. The same type also implements
/// `CommitSequence` (single-version commit, `vm/libcalls/single_version_commit/`)
/// and `MvccCommitSequence` (MVCC terminal commit, `vm/libcalls/mvcc_commit/`).
/// The commit point stays the shared one: a hook may write before it or
/// install after it, never decide durability itself. Checklist: component
/// manual M02 2.7.
pub(crate) trait LoggingScheme: 'static {
    /// Public identity: manifests, build reports and errors.
    const KIND: TransactionLoggingScheme;
    /// Benchmark label. Test-only: the benchmark is a test module.
    #[cfg(test)]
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
    /// Every persistent GC cycle ends with a control capture, the recovery
    /// baseline: it certifies each survivor, by a copy or by a witness where
    /// it lies as the addressing's `GC_WITNESSES_SURVIVORS` says, and a cycle
    /// cannot skip it (Zero). In-place schemes have none: their survivors move
    /// only in the separate in-place compaction step, which a
    /// `TransactionGcReclamation::NonMoving` cycle skips (compatibility rule 5).
    const GC_CONTROL_CAPTURE: bool = Self::CERTIFIED_COPY_ALLOWED;
    /// The store for versions an in-place home overwrites: the GC marker's E
    /// view, delayed installs, and MVCC snapshot reads (`version_store.rs`).
    type VersionStore: VersionStore;
    /// [`VersionStore::KIND`] of [`Self::VersionStore`].
    const VERSION_STORE: VersionStoreKind = <Self::VersionStore as VersionStore>::KIND;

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

    /// The data stream every image of this scheme is appended to (linear
    /// memory and in-place objects alike): the undo stream (Zero, Undo) or
    /// the redo image stream (Redo). A region holds image chunks of this
    /// stream only; the control protocol tracks them as the stream's linear
    /// data role ([`IMAGE_LOG_STREAM_TAG`]).
    const IMAGE_LOG: DurableDataStream;

    /// Build the image for one staged granule of `tmemory`.
    fn prepare_tmemory_image(
        tmemory: &TMemory,
        owner_instance: Option<u32>,
        memory_index: u32,
        granule_index: u64,
        bytes: &[u8],
    ) -> Result<Self::TMemoryImage>;

    /// [`Self::prepare_tmemory_image`] for a granule beyond the current size,
    /// within the capacity an MVCC commit reserved for its growth.
    #[cfg(feature = "transaction-mvcc")]
    fn prepare_tmemory_image_within_capacity(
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
        const IMAGE_LOG: DurableDataStream = DurableDataStream::TMemoryUndo;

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

        #[cfg(feature = "transaction-mvcc")]
        fn prepare_tmemory_image_within_capacity(
            tmemory: &TMemory,
            owner_instance: Option<u32>,
            memory_index: u32,
            granule_index: u64,
            bytes: &[u8],
        ) -> Result<PendingGranuleUndo> {
            tmemory.prepare_tmemory_undo_record_within_capacity_for_mvcc(
                owner_instance,
                memory_index,
                granule_index,
                bytes,
            )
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
    #[cfg(test)]
    const NAME: &'static str = "zero";
    const MANIFEST_BITS: u8 = 0;
    const IN_PLACE_OBJECTS: bool = false;
    const HOMES_AFTER_COMMIT: bool = false;
    const ACCEPTS_REDO_RECORDS: bool = false;
    type VersionStore = NoVersionStore;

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
    #[cfg(test)]
    const NAME: &'static str = "undo";
    const MANIFEST_BITS: u8 = 1 << 4;
    const IN_PLACE_OBJECTS: bool = true;
    const HOMES_AFTER_COMMIT: bool = false;
    const ACCEPTS_REDO_RECORDS: bool = false;
    type VersionStore = PreImageStore;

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
    #[cfg(test)]
    const NAME: &'static str = "redo";
    const MANIFEST_BITS: u8 = 2 << 4;
    const IN_PLACE_OBJECTS: bool = true;
    const HOMES_AFTER_COMMIT: bool = true;
    const ACCEPTS_REDO_RECORDS: bool = true;
    // The marker reads `read_bytes(id, E)`: an image committed before E that a
    // pin kept out of the home is part of the E version.
    type VersionStore = DelayedInstallStore;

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
    const IMAGE_LOG: DurableDataStream = DurableDataStream::RedoImage;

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

    #[cfg(feature = "transaction-mvcc")]
    fn prepare_tmemory_image_within_capacity(
        tmemory: &TMemory,
        owner_instance: Option<u32>,
        memory_index: u32,
        granule_index: u64,
        bytes: &[u8],
    ) -> Result<PendingGranuleRedo> {
        tmemory.prepare_tmemory_redo_record_within_capacity_for_mvcc(
            owner_instance,
            memory_index,
            granule_index,
            bytes,
        )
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

/// The physical stream tag (bits 30-31 of a data stream id) of the selected
/// scheme's image log, [`LoggingScheme::IMAGE_LOG`]. The control protocol's
/// linear data role (`undo_chunks`, the captured "undo" data floors) is this
/// stream: undo chunks under Zero and Undo, redo image chunks under Redo.
pub(crate) const IMAGE_LOG_STREAM_TAG: u32 =
    <SelectedLoggingScheme as LoggingScheme>::IMAGE_LOG.stream_tag();
/// The chunk kind of [`IMAGE_LOG_STREAM_TAG`] chunks.
pub(crate) const IMAGE_LOG_BLOCK_KIND: crate::runtime::vm::block_region::GcBlockKind =
    <SelectedLoggingScheme as LoggingScheme>::IMAGE_LOG.block_kind();
/// The linear data role (2: undo, 3: redo images) this build never appends.
pub(crate) const UNUSED_IMAGE_LOG_ROLE: u32 = if IMAGE_LOG_STREAM_TAG >> 30 == 2 {
    3
} else {
    2
};
// Only a build that decodes Redo records logs Redo images.
const _: () = assert!(
    (IMAGE_LOG_STREAM_TAG >> 30 == 3)
        == <SelectedLoggingScheme as LoggingScheme>::ACCEPTS_REDO_RECORDS
);

// The build's logging scheme: first match wins, so two schemes are rejected
// in the first arm (as `build.rs` does); neither feature is Zero logging.
cfg_select! {
    all(feature = "transaction-logging-undo", feature = "transaction-logging-redo") => {
        compile_error!(
            "select at most one primary logging scheme: \
             transaction-logging-undo or transaction-logging-redo"
        );
    }
    feature = "transaction-logging-undo" => {
        /// The scheme compiled into this library.
        pub(crate) type SelectedLoggingScheme = UndoLogging;
    }
    feature = "transaction-logging-redo" => {
        /// The scheme compiled into this library.
        pub(crate) type SelectedLoggingScheme = RedoLogging;
    }
    _ => {
        /// The scheme compiled into this library.
        pub(crate) type SelectedLoggingScheme = ZeroLogging;
    }
}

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

    /// [`LoggingScheme::GC_CONTROL_CAPTURE`] of this scheme.
    pub(crate) const fn gc_control_capture(self) -> bool {
        match self {
            Self::Zero => ZeroLogging::GC_CONTROL_CAPTURE,
            Self::Undo => UndoLogging::GC_CONTROL_CAPTURE,
            Self::Redo => RedoLogging::GC_CONTROL_CAPTURE,
        }
    }

    /// [`LoggingScheme::HOMES_AFTER_COMMIT`] of this scheme.
    pub(crate) const fn homes_after_commit(self) -> bool {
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

    /// [`LoggingScheme::VERSION_STORE`] of this scheme.
    pub(crate) const fn version_store(self) -> VersionStoreKind {
        match self {
            Self::Zero => ZeroLogging::VERSION_STORE,
            Self::Undo => UndoLogging::VERSION_STORE,
            Self::Redo => RedoLogging::VERSION_STORE,
        }
    }
}

#[cfg(test)]
mod tests;
