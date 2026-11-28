//! Durability logging schemes.
//!
//! One *primary* scheme is compiled into the library. Object storage defines
//! it, and transactional linear memory follows it:
//!
//! | Primary | Objects | Linear memory | Commit point |
//! |---|---|---|---|
//! | `Zero` (default) | out-of-place versions: the data is the log | undo, in place | commit bit on the transaction's last log entry |
//! | `Undo` | in-place homes, before-images logged | undo, in place | the same commit bit |
//! | `Redo` | in-place homes, after-images logged | redo, installed after commit | the same commit bit |
//!
//! Under `Zero`, linear memory keeps the undo path it has always used, so the
//! commit bit on the last entry commits objects and memory together. Under
//! `Undo` and `Redo` both domains follow that scheme's own commit sequence
//! (when images are logged and homes written around the shared commit
//! point), so a transaction never mixes commit mechanisms.
//!
//! Each scheme owns its commit sequence through the same three steps:
//!
//! | Scheme | `prepare` (before the commit point) | `commit` | `finish` (after it) |
//! |---|---|---|---|
//! | Zero | write all data records, make them durable, write one log entry per record | set the commit bit on the last entry | update the object table |
//! | Undo | log before-images and make them durable, then write homes in place and make them durable | set the commit bit on the last entry | retire the before-images |
//! | Redo | log after-images and make them durable | set the commit bit on the last entry | install the homes, make them durable, retire the after-images |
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

/// The MVCC-only hooks of a scheme (`MvccLoggingScheme`), declared once for
/// MVCC builds.
#[cfg(feature = "transaction-mvcc")]
pub(crate) mod mvcc;

// At most one primary logging feature is enforced by `build.rs`
// (`check_transaction_component_selection`).

/// A durability logging scheme: it decides where object data lives (new
/// out-of-place versions, or in-place homes), which image every in-place
/// write logs before the commit point (an undo before-image or a redo
/// after-image), and whether homes are written before or after that point.
/// Its constants state those decisions; its hooks are the scheme-specific
/// prepare steps of the commit (M02 2.2, 2.3).
///
/// Implemented by [`ZeroLogging`] (the default), [`UndoLogging`] and
/// [`RedoLogging`] in this file; the build's scheme is
/// [`SelectedLoggingScheme`], chosen by at most one `transaction-logging-*`
/// feature. Every call is static: `<SelectedLoggingScheme as LoggingScheme>`.
///
/// Callers: the single-version commit (`vm/libcalls/single_version_commit.rs`:
/// object staging and every image), the MVCC terminal commit
/// (`vm/libcalls/mvcc_commit.rs`), the standalone linear-memory commit
/// (`TransactionState::commit_tmemory_owned_inner`) and the MVCC benchmark
/// harness (`state/benchmark_mvcc.rs`). The facts are read by the derived
/// constants (`components/derived.rs`, `version_store.rs`), the compatibility
/// matrix (`components/compatibility.rs`, through the
/// [`TransactionLoggingScheme`] mirrors), the manifest check (`reopen.rs`),
/// the durable record decoder (`REDO_FORMAT`), persistent GC and image-log
/// retirement.
///
/// Contract: the commit point (the commit bit on the last log entry of the
/// transaction's run) and recovery's classification of a run as committed by
/// that bit are shared by every scheme, so a transaction never mixes commit
/// mechanisms. What recovery then does with the images differs: it rolls back
/// uncommitted undo images and replays committed redo images (M02 2.4). A
/// hook may log or write before the commit point, or install after it, but
/// never decides durability. The facts are `const`, so every derived fact and
/// its const-assert pin is checked at compile time.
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
    /// The scheme's public identity, the [`TransactionLoggingScheme`] variant
    /// it mirrors. Read by [`TransactionLoggingScheme::compiled`] (build
    /// reports, `TransactionBuildComponents::compiled` in `components.rs`),
    /// the manifest check at reopen (`reopen.rs`: a store written by another
    /// scheme is rejected with both names) and the scheme-to-store const
    /// assert in `version_store.rs`.
    const KIND: TransactionLoggingScheme;
    /// The scheme's benchmark label ("zero", "undo", "redo"), reported as
    /// `compiled_logging_scheme_name` (`benchmark/config.rs`). Test-only:
    /// the benchmark is a test module.
    #[cfg(test)]
    const NAME: &'static str;
    /// The scheme's code in bits 4-5 of the checked manifest's
    /// recovery-format byte (Zero 0, Undo `0x10`, Redo `0x20`; `0x30` is the
    /// only free value). Written by `CheckedModule::manifest_format` beside
    /// the collector's format in bits 0-3; decoded at reopen by
    /// `TransactionLoggingScheme::from_manifest_bits`, which must accept it.
    /// Zero is 0, so every manifest written before the schemes existed reads
    /// as Zero and new Zero manifests are byte-identical.
    const MANIFEST_BITS: u8;
    /// Objects live in mutable in-place homes (Undo, Redo); false: every
    /// committed object version is a new out-of-place record (Zero). The
    /// root fact of the in-place design: it drives the derived constants of
    /// `components/derived.rs` (pinned there to the logging features),
    /// compatibility rules 1-4 and the default collector
    /// (`components/compatibility.rs`), the home store's counters, and the
    /// GC rule that an interleaved mark interrupted by a crash cannot resume.
    const IN_PLACE_OBJECTS: bool;
    /// Homes (objects and linear memory) are written after the commit point
    /// (Redo) rather than before it (Undo, and Zero, whose linear memory uses
    /// undo). Read by both commit drivers (`commit_staged_tmemory_records`
    /// returns Redo's linear-memory homes for `finish_after_commit`; the MVCC
    /// commit installs them after the record), by the standalone
    /// linear-memory commit, by the MVCC in-place staging (which image an
    /// entry registers) and by the default of
    /// [`Self::IMAGE_RETIREMENT_NEEDS_FLOORS`].
    const HOMES_AFTER_COMMIT: bool;
    /// This build decodes the Redo formats: log entry role 3, data role 4 and
    /// block kind 5 (`vm/memory/tmemory/durable_log.rs`, `REDO_FORMAT`).
    /// Every other build rejects them, so a store written under Redo fails
    /// closed under Zero or Undo. A const assert below ties it to
    /// [`IMAGE_LOG_STREAM_TAG`]: only a Redo-decoding build logs redo images.
    const ACCEPTS_REDO_RECORDS: bool;
    /// Committed image-only log blocks may retire at commit only while the
    /// region is known to hold no uncommitted undo image: the committed
    /// versions those blocks record are the floors that keep recovery from
    /// rolling a granule back below them, and undo-based schemes (Zero, Undo)
    /// wrote their homes before the commit point. Read by
    /// `TransactionState::retire_committed_image_logs`, which retires nothing
    /// while `image_log_retirement_blocked` (set when recovery found a
    /// possible uncommitted undo image, or a failed commit of this runtime may
    /// have left one) when this is true. False for Redo, whose guards are the
    /// outstanding image-chunk retirements.
    const IMAGE_RETIREMENT_NEEDS_FLOORS: bool = !Self::HOMES_AFTER_COMMIT;
    /// Persistent GC may copy live objects under certificates (the control
    /// capture, the mixed-chunk cleaner). A copy certificate checksums bytes
    /// that later in-place writes change, so in-place homes never allow it.
    /// Read by the cleaner (`durable_gc/cleaner.rs`: no copy selection when
    /// false), by the paged post-mark (`advance_paged_postmark`), and as the
    /// default of [`Self::GC_CONTROL_CAPTURE`].
    const CERTIFIED_COPY_ALLOWED: bool = !Self::IN_PLACE_OBJECTS;
    /// The scheme needs a control capture at the end of every persistent GC
    /// cycle as its recovery baseline: the capture certifies each survivor,
    /// by a copy or by a witness where it lies (the addressing's
    /// `GC_WITNESSES_SURVIVORS`), and a cycle cannot skip it (Zero). False
    /// for the in-place schemes: their survivors are moved only by the
    /// separate in-place compaction step (object table) or the moving epoch
    /// (offsets). Whether a capture actually runs is
    /// `components::derived::CONTROL_CAPTURE_RUNS`, which also runs one,
    /// with witnesses only, for in-place homes on offsets
    /// (`GC_CHAIN_MEMBERS`). Compatibility rule 5 reads it: a `NonMoving`
    /// reclamation needs an addressing that witnesses survivors when it is
    /// true.
    const GC_CONTROL_CAPTURE: bool = Self::CERTIFIED_COPY_ALLOWED;
    /// The store for the versions an in-place home does not hold: the GC
    /// marker's E view, Redo's committed images not yet installed, and MVCC
    /// snapshot reads (`version_store.rs`, M06 6.1). Bound: [`VersionStore`].
    /// Zero uses [`NoVersionStore`], Undo [`PreImageStore`], Redo
    /// [`DelayedInstallStore`]; `SelectedVersionStore` is the build's.
    type VersionStore: VersionStore;
    /// [`VersionStore::KIND`] of [`Self::VersionStore`], as a value. Read by
    /// `RegionHomeVersions::for_selected_scheme` (`HomeVersionMode::for_kind`:
    /// no region store for `None`), the benchmark report and, through
    /// `TransactionLoggingScheme::version_store`, compatibility rules 1, 3
    /// and 4. Never overridden.
    const VERSION_STORE: VersionStoreKind = <Self::VersionStore as VersionStore>::KIND;

    // ---- prepare: before the commit point --------------------------------

    /// Split the transaction's staged objects into new-version
    /// `publications` (every object under Zero; new objects under Undo and
    /// Redo, whose first committed record becomes their home) and in-place
    /// `home_updates` (committed persistent objects with a durable home,
    /// Undo and Redo). Called once per single-version commit, after the
    /// staged memory sizes and linear memory are logged and before the
    /// publications are made durable (`vm/libcalls/single_version_commit.rs`,
    /// M02 2.3.3 step 6). A log that cannot overwrite in place (volatile,
    /// multi-region) keeps publishing new versions, except that a durable log
    /// under offsets fails the commit (`HOMES_NEED_IN_PLACE_LOG`: an
    /// out-of-place version would become a chain record). An error aborts the
    /// commit before its commit point.
    fn stage_object_payloads(
        state: &mut TransactionState,
        object_table: &mut ObjectTable,
        publications: &mut Vec<PendingPublication>,
        home_updates: &mut Vec<ObjectHomeUpdate>,
    ) -> Result<()>;

    /// Log every in-place home's image of a commit before the commit point,
    /// at once: the bytes each holds now (Undo, undo before-images) or the
    /// bytes it will hold (Redo, redo after-images), on [`Self::IMAGE_LOG`];
    /// every body, one flush and fence, every entry, one flush and fence
    /// (`StreamPublisher::publish_images_before_commit`). `versions[i]` is the
    /// image version of `updates[i]`. Called only through
    /// `TransactionState::publish_object_images_before_commit`, which takes
    /// the versions from the region's object image clock (and fails without
    /// a shared region runtime): by the single-version commit after the
    /// publications (M02 2.3.3 step 8), and by the MVCC commit's
    /// `install_mvcc_home_values`. The last returned log entry is the
    /// commit's newest marker; the last one carries the commit point. Zero
    /// has no home updates, so its (undo) impl is never reached.
    fn publish_object_images(
        state: &mut TransactionState,
        stream_id: u32,
        txid: u32,
        updates: &[&ObjectHomeUpdate],
        versions: &[u32],
    ) -> Result<Vec<PendingCommitLogEntry>>;

    /// The image logged for one linear-memory granule, built by
    /// [`Self::prepare_tmemory_image`] and consumed by
    /// [`Self::publish_tmemory_image`]: `PendingGranuleUndo` (an undo
    /// before-image; Zero, Undo) or `PendingGranuleRedo` (a redo after-image;
    /// Redo). No bound: only the scheme's own hooks read it.
    type TMemoryImage;

    /// The data stream every image of this scheme is appended to (linear
    /// memory and in-place objects alike): `TMemoryUndo` (Zero, Undo) or
    /// `RedoImage` (Redo). A region holds image chunks of this stream only;
    /// the control protocol tracks them as the stream's linear data role
    /// ([`IMAGE_LOG_STREAM_TAG`], [`IMAGE_LOG_BLOCK_KIND`],
    /// [`UNUSED_IMAGE_LOG_ROLE`]), and `TMemory` picks its log role from it.
    const IMAGE_LOG: DurableDataStream;

    /// Build the image of one staged granule of `tmemory`, whose new
    /// contents are `bytes` (one whole granule): Undo reads the committed
    /// bytes the granule holds now, Redo copies `bytes`; both version it one
    /// above the granule's current version (the version the home write will
    /// give it) and name it by owner instance, memory and granule. Called
    /// for every staged granule of a durable (non-volatile) memory before any
    /// image is logged, by both commit drivers and the standalone
    /// linear-memory commit. Errors (a granule outside the memory, a length
    /// mismatch, version overflow) abort the commit before its commit point.
    /// For a granule beyond the current size under MVCC, see
    /// `MvccLoggingScheme::prepare_tmemory_image_within_capacity`.
    fn prepare_tmemory_image(
        tmemory: &TMemory,
        owner_instance: Option<u32>,
        memory_index: u32,
        granule_index: u64,
        bytes: &[u8],
    ) -> Result<Self::TMemoryImage>;

    /// Append one granule image to [`Self::IMAGE_LOG`] before the commit
    /// point: data record, flush, fence, then its log entry, flush, fence
    /// (M02 2.3.4). Undo-image schemes write the home only after this
    /// returns; Redo writes it after the commit point. The image's chunk is
    /// recorded as pending on the stream, for retirement once the commit
    /// resolves. Returns the log entry, which the caller keeps as the
    /// commit's newest marker (the last marker carries the commit point).
    fn publish_tmemory_image(
        state: &mut TransactionState,
        stream_id: u32,
        txid: u32,
        image: &Self::TMemoryImage,
    ) -> Result<PendingCommitLogEntry>;

    /// [`Self::publish_tmemory_image`] for every granule image of a commit at
    /// once: every body, one flush and fence, every entry, one flush and
    /// fence. Returns the entries in order; the last is the commit's newest
    /// marker.
    fn publish_tmemory_images(
        state: &mut TransactionState,
        stream_id: u32,
        txid: u32,
        images: &[Self::TMemoryImage],
    ) -> Result<Vec<PendingCommitLogEntry>>;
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

        /// Logs each `update.before` (the home's current bytes) as an undo
        /// image on the `TMemoryUndo` stream, through the same writer as
        /// linear memory, batched. The chunks join
        /// `pending_linear_undo_chunks` until the commit resolves. Undo only:
        /// under Zero no home update exists, so this is never called.
        fn publish_object_images(
            state: &mut TransactionState,
            stream_id: u32,
            txid: u32,
            updates: &[&ObjectHomeUpdate],
            versions: &[u32],
        ) -> Result<Vec<PendingCommitLogEntry>> {
            let images = updates
                .iter()
                .zip(versions)
                .map(|(update, &version)| undo_object_image(update, version))
                .collect::<Vec<_>>();
            state.publish_tmemory_undo_images(stream_id, txid, &images)
        }

        /// Delegates to `TMemory::prepare_tmemory_undo_record`: checks the
        /// granule against the current byte length and `bytes` against the
        /// granule size, copies the granule's committed bytes (the
        /// before-image; `bytes` itself is not kept) and versions it one above
        /// the granule's current version. One copy of a granule per call.
        fn prepare_tmemory_image(
            tmemory: &TMemory,
            owner_instance: Option<u32>,
            memory_index: u32,
            granule_index: u64,
            bytes: &[u8],
        ) -> Result<PendingGranuleUndo> {
            tmemory.prepare_tmemory_undo_record(owner_instance, memory_index, granule_index, bytes)
        }

        /// `TransactionState::publish_tmemory_undo_before_in_place_write`:
        /// marks the stream's lease uncommitted and image-logged, appends the
        /// image (two flushes, two fences) and records its chunk in
        /// `pending_linear_undo_chunks`. The caller writes the granule only
        /// after this returns.
        fn publish_tmemory_image(
            state: &mut TransactionState,
            stream_id: u32,
            txid: u32,
            image: &PendingGranuleUndo,
        ) -> Result<PendingCommitLogEntry> {
            state.publish_tmemory_undo_before_in_place_write(stream_id, txid, image)
        }

        /// `TransactionState::publish_tmemory_undo_images`: every image, one
        /// fence for the bodies and one for the entries. The caller writes
        /// the granules only after this returns.
        fn publish_tmemory_images(
            state: &mut TransactionState,
            stream_id: u32,
            txid: u32,
            images: &[PendingGranuleUndo],
        ) -> Result<Vec<PendingCommitLogEntry>> {
            state.publish_tmemory_undo_images(stream_id, txid, images)
        }
    };
}

/// The default logging scheme: an object is never overwritten; every committed
/// object version is a new out-of-place data record ("the data is the log"),
/// and durable linear memory logs undo before-images and is written in place
/// before the commit point. Implements `LoggingScheme`, `MvccLoggingScheme`
/// (`logging/mvcc.rs`, MVCC builds), `CommitSequence` (single-version builds)
/// and `MvccCommitSequence` (MVCC builds), the last two with every default.
///
/// **Selected by:** the default: `SelectedLoggingScheme` is `ZeroLogging`
/// when neither `transaction-logging-undo` nor `transaction-logging-redo` is
/// enabled (the `_` arm of the `cfg_select!` below). Manifest code 0 in bits
/// 4-5 of the recovery-format byte, so manifests written before the schemes
/// existed read as Zero.
///
/// **Compared with siblings:** `UndoLogging` and `RedoLogging` keep one
/// mutable home record per persistent object and log an image of every home
/// they overwrite. Zero overwrites no object, so it logs no object image,
/// writes no home, keeps no version store (`NoVersionStore`) and has no home
/// hook around the commit point. The price is paid in storage and GC: each
/// commit appends a whole new record per written object, the new versions
/// are installed after the commit point, and persistent GC must reclaim the
/// superseded records, with a control capture at the end of every cycle
/// (`GC_CONTROL_CAPTURE` is true only here). Recovery ignores the records of
/// an uncommitted run and rolls linear memory back from its undo images.
///
/// **State:** stateless marker; its `CommitSequence::HomeCommit` is `()`.
///
/// **Hot path:** this is the performance-critical scheme. A single-version
/// commit stages objects through `commit_object_payloads_into`, which yields
/// no home update and skips the in-place log check, so the driver's object
/// image loop, `finalize_home_updates` and every version-store registration
/// do not run, and every `CommitSequence` hook is the empty default, inlined
/// by static dispatch. Each durable linear-memory granule costs one undo data
/// record and one log entry, each followed by a flush and a fence, plus a
/// read of the granule's committed bytes. On reads, `HOME_OVERLAY` and
/// `VALIDATED_HOME_READS` are false and the region keeps no version store
/// (`RegionHomeVersions::for_selected_scheme` returns `None`), so no read
/// consults one. Never reached under Zero: `publish_object_images` (no home
/// update), every `VersionStore` hook, and the in-place MVCC commit steps (no
/// object is registered in a store).
///
/// Manual: M02 2.1 (Overview), 2.6 (Scheme comparison).
pub(crate) struct ZeroLogging;
/// In-place undo logging: each persistent object keeps one mutable home
/// record; before the commit point a commit logs the bytes the home holds now
/// (an undo before-image), then overwrites the home in place. Linear memory
/// uses the same undo images. Implements `LoggingScheme`,
/// `MvccLoggingScheme`, `CommitSequence` (`commit_sequence/undo.rs`) and
/// `MvccCommitSequence` (`mvcc_commit_sequence/undo.rs`).
///
/// **Selected by:** cargo feature `transaction-logging-undo` (which also
/// enables `transaction-gc-reference`, the default collector of in-place
/// homes); `SelectedLoggingScheme` is then `UndoLogging`. Manifest code
/// `0x10`.
///
/// **Compared with siblings:** unlike `ZeroLogging` it overwrites objects in
/// place, so no superseded object record accumulates and GC needs no control
/// capture; each overwrite instead costs an undo image and a durable home
/// write before the commit point, and a reader that needs the old version
/// (an MVCC snapshot, the GC marker at E) reads it from a `PreImageStore`.
/// Unlike `RedoLogging`, a home holds the newest committed version as soon as
/// the commit point passes, so nothing is installed after the commit and
/// readers never find a newer version in the store; the cost is that a
/// failed commit must restore every home it began to write, and recovery
/// rolls uncommitted homes back from the undo images. A log that cannot
/// overwrite in place (volatile, multi-region) falls back to new versions
/// as under Zero; under offsets a durable log without in-place homes fails
/// the commit (`HOMES_NEED_IN_PLACE_LOG`).
///
/// **State:** stateless marker; a commit's state is `PreImageCommit`
/// (single-version) or the shared `MvccInPlaceHomes` (MVCC).
///
/// **Hot path:** per overwritten object: one undo data record and log entry
/// (each flushed and fenced), one `Arc<[u8]>` copy of the before-image
/// registered under the store's shard write lock, and one durable home
/// overwrite; at the commit point one stamp per commit and one publish per
/// object. Not on the Zero path.
///
/// Manual: M02 2.3.3 (Driver order), 2.6 (Scheme comparison); M06 6.3 (The
/// commit side).
pub(crate) struct UndoLogging;
/// In-place redo logging: each persistent object keeps one mutable home
/// record; before the commit point a commit logs the bytes the home will
/// hold (a redo after-image), and the homes, of objects and of linear memory,
/// are installed after the commit point. Implements `LoggingScheme`,
/// `MvccLoggingScheme`, `CommitSequence` (`commit_sequence/redo.rs`) and
/// `MvccCommitSequence` (`mvcc_commit_sequence/redo.rs`). The only scheme
/// whose build decodes the Redo record formats (`ACCEPTS_REDO_RECORDS`).
///
/// **Selected by:** cargo feature `transaction-logging-redo` (which also
/// enables `transaction-gc-reference`); `SelectedLoggingScheme` is then
/// `RedoLogging`. Manifest code `0x20`.
///
/// **Compared with siblings:** like `UndoLogging` it overwrites in-place
/// homes, but no home is touched before the commit point, so a failed commit
/// only drops its pending store entries and recovery replays the newest
/// committed image instead of rolling back. The cost is a window in which
/// the home lags the newest committed version: the `DelayedInstallStore`
/// holds the committed image until it is installed (behind a GC pin or, with
/// MVCC, the snapshot horizon, possibly long after the commit), every
/// current read must ask the store first (`CURRENT_IN_STORE`), and the redo
/// chunks stay in the log until the last image of the transaction is
/// installed or superseded. The same fallback to new versions as Undo
/// applies on a log without in-place homes.
///
/// **State:** stateless marker; a commit's state is `DelayedInstallCommit`
/// (single-version) or the shared `MvccInPlaceHomes` (MVCC).
///
/// **Hot path:** per overwritten object: one redo data record and log entry
/// (each flushed and fenced) and one after-image registration in the store;
/// after the commit point one durable home install per object, as far as the
/// pins allow (each under the store's shard write lock), and one flushed
/// write per linear-memory granule. Not on the Zero path.
///
/// Manual: M02 2.3.3 (Driver order), 2.6 (Scheme comparison); M06 6.3 (The
/// commit side).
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

    /// Every staged object becomes a new-version publication
    /// (`TransactionState::commit_object_payloads_into`); `home_updates` is
    /// left empty, so no object image or home hook runs for this commit. No
    /// in-place log check is made.
    fn stage_object_payloads(
        state: &mut TransactionState,
        object_table: &mut ObjectTable,
        publications: &mut Vec<PendingPublication>,
        _home_updates: &mut Vec<ObjectHomeUpdate>,
    ) -> Result<()> {
        state.commit_object_payloads_into(object_table, publications)?;
        Ok(())
    }

    // Zero has no in-place object homes, so `publish_object_images` is never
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

    /// `TransactionState::commit_object_payloads_into_with_homes`: a committed
    /// persistent object with a durable home becomes a home update, a new one
    /// a publication. On a log without in-place homes every object is a
    /// publication; under offsets a durable such log is an error.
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

    /// The same split as `UndoLogging`
    /// (`TransactionState::commit_object_payloads_into_with_homes`); only the
    /// image logged for each home update differs.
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

    /// Logs each `update.after` (the bytes the home will hold) as a redo
    /// image on the `RedoImage` stream (log role 3, data role 4), batched.
    /// The chunks join `pending_redo_chunks` and stay there until every home
    /// of the transaction is installed (`finish_tmemory_redo_install`). The
    /// homes are not touched.
    fn publish_object_images(
        state: &mut TransactionState,
        stream_id: u32,
        txid: u32,
        updates: &[&ObjectHomeUpdate],
        versions: &[u32],
    ) -> Result<Vec<PendingCommitLogEntry>> {
        let images = updates
            .iter()
            .zip(versions)
            .map(|(update, &version)| redo_object_image(update, version))
            .collect::<Vec<_>>();
        state.publish_tmemory_redo_images(stream_id, txid, &images)
    }

    /// Delegates to `TMemory::prepare_tmemory_redo_record`: checks the granule
    /// against the current byte length, copies `bytes` (the after-image) and
    /// versions it one above the granule's current version. Reads nothing
    /// from the memory.
    fn prepare_tmemory_image(
        tmemory: &TMemory,
        owner_instance: Option<u32>,
        memory_index: u32,
        granule_index: u64,
        bytes: &[u8],
    ) -> Result<PendingGranuleRedo> {
        tmemory.prepare_tmemory_redo_record(owner_instance, memory_index, granule_index, bytes)
    }

    /// `TransactionState::publish_tmemory_redo_before_commit`: the same append
    /// and lease marking as the undo path, with the chunk recorded in
    /// `pending_redo_chunks`. The granule is written only after the commit
    /// point (`finish_after_commit`, or the MVCC commit's install).
    fn publish_tmemory_image(
        state: &mut TransactionState,
        stream_id: u32,
        txid: u32,
        image: &PendingGranuleRedo,
    ) -> Result<PendingCommitLogEntry> {
        state.publish_tmemory_redo_before_commit(stream_id, txid, image)
    }

    /// `TransactionState::publish_tmemory_redo_images`: every after-image,
    /// one fence for the bodies and one for the entries.
    fn publish_tmemory_images(
        state: &mut TransactionState,
        stream_id: u32,
        txid: u32,
        images: &[PendingGranuleRedo],
    ) -> Result<Vec<PendingCommitLogEntry>> {
        state.publish_tmemory_redo_images(stream_id, txid, images)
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
        /// The scheme compiled into this library: `UndoLogging`, selected by
        /// `transaction-logging-undo`. The other arms select `RedoLogging`
        /// (`transaction-logging-redo`) and `ZeroLogging` (neither, the
        /// default); both features together fail to compile.
        pub(crate) type SelectedLoggingScheme = UndoLogging;
    }
    feature = "transaction-logging-redo" => {
        /// The scheme compiled into this library: `RedoLogging`, selected by
        /// `transaction-logging-redo`. The other arms select `UndoLogging`
        /// (`transaction-logging-undo`) and `ZeroLogging` (neither, the
        /// default); both features together fail to compile.
        pub(crate) type SelectedLoggingScheme = RedoLogging;
    }
    _ => {
        /// The scheme compiled into this library: `ZeroLogging`, the default,
        /// selected when neither `transaction-logging-undo` (`UndoLogging`) nor
        /// `transaction-logging-redo` (`RedoLogging`) is enabled.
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
    #[cfg(test)]
    pub(crate) const fn homes_after_commit(self) -> bool {
        match self {
            Self::Zero => ZeroLogging::HOMES_AFTER_COMMIT,
            Self::Undo => UndoLogging::HOMES_AFTER_COMMIT,
            Self::Redo => RedoLogging::HOMES_AFTER_COMMIT,
        }
    }

    /// [`LoggingScheme::MANIFEST_BITS`] of this scheme.
    #[cfg(test)]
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
