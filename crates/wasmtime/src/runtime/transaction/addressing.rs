//! Persistent addressing modes. A mode names what a persistent reference word
//! denotes and how a read resolves it.
//!
//! [`Addressing`] holds a mode's facts and associated types. Its hooks are
//! grouped by concern into sub-traits, each implemented by every mode:
//!
//! | Trait | Hooks |
//! |---|---|
//! | [`CommitAddressing`] | classify, admit and validate a commit; relocate at the commit point; publish; settle the outcome |
//! | [`ReferenceAddressing`] | decode and encode reference words and durable root slots; resolve identities |
//! | [`ExternAddressing`] | the Store's extern bridge words and durable extern bindings; native exception payload words |
//! | [`MutatorAddressing`] | the per-Store mutator's segment and workspace epoch |
//! | [`ObjectAccessAddressing`] | object reads and writes through a reference word; the mode's read cache ahead of the canonical read |
//! | [`HomeAddressing`] | in-place object homes: which committed writes overwrite a home, and the mode's own check of a home overwrite |
//! | [`GcRecordFormat`] (`addressing/gc_format.rs`, the provided type `Addressing::Gc`) | the durable GC record format: control-record identifiers, envelope size, survivor proofs, survivor witness framing |
//! | [`RecoveryStaging`] (`addressing/recovery_staging.rs`, the provided type `Addressing::Recovery`) | staged install from a recovered region |
//! | `MvccAddressing` (`addressing/mvcc.rs`, MVCC builds) | the native graph and committed targets of an MVCC commit |
//! | `MvccExternAddressing` (`addressing/mvcc.rs`, MVCC builds) | explicit durable extern bindings |
//!
//! `SelectedAddressing` picks the build's mode; dispatch is static.
//! `ObjectAccessAddressing` is the one sub-trait only the selected mode
//! implements: its hooks run the selected state's own read paths (the object
//! table's record cache, the offset chains), which exist in that build only.
//!
//! [`CompleteAddressing`] is the checklist: one blanket-implemented bound
//! over `Addressing` and every sub-trait a compiled mode implements. A
//! `const _` assertion per compiled mode, and one for the selected mode
//! (which adds `ObjectAccessAddressing`), turn a missing sub-trait into a
//! compile error naming the trait and component manual M04 4.10.

use super::persist::{DurableSink, PendingCommitLogEntry, PendingPublication, StreamPublisher};
use super::region_runtime::TransactionRegionRuntime;
use super::state::{PersistentRootDelta, TransactionStateG};
use super::visibility::ReadBackoffOf;
use super::{
    ObjectId, ObjectTable, TransactionAddressingMode, TransactionBuildComponents,
    TransactionComponents,
};
use super::ObjectValueAbi;
use super::object_value::{ObjectRead, ObjectReadResult};
use super::{ObjectValue, durable_ref::DurableExternIdentity};
use crate::prelude::*;
use crate::runtime::store::StoreOpaque;
use wasmtime_environ::TransactionRefBits;

mod gc_format;
pub(crate) use gc_format::{
    GcRecordFormat, ObjectTableGcFormat, SelectedGcFormat, SelectedOffsetGcFormat,
};
mod recovery_staging;
pub(crate) use recovery_staging::{NoRecoveryStaging, RecoveryStaging};

// The hooks a mode needs only under the selected visibility. MVCC builds
// compile `MvccAddressing` and require it of every mode; a single-version
// build requires nothing (a blanket-implemented empty trait).
cfg_select! {
    feature = "transaction-mvcc" => {
        mod mvcc;
        pub(crate) use mvcc::{MvccAddressing, MvccExternAddressing};
        pub(crate) use mvcc::MvccAddressing as VisibilityAddressing;
    }
    _ => {
        /// The addressing hooks the selected visibility needs from every
        /// mode: none in a single-version build (`MvccAddressing`, with
        /// `MvccExternAddressing`, in an MVCC build). Part of
        /// [`CompleteAddressing`].
        ///
        /// # Implementing
        ///
        /// Nothing to implement: every type has the blanket impl.
        pub(crate) trait VisibilityAddressing {}
        impl<A: ?Sized> VisibilityAddressing for A {}
    }
}

/// What a transactional reference word is, decoded without touching a store.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RefClass {
    /// The null reference.
    Null,
    /// An unboxed 31-bit integer.
    I31(i32),
    /// A process-local object handle.
    Volatile(u32),
    /// A Store extern bridge handle (offset addressing only).
    Extern(u32),
    /// A word that names a persistent object by its physical location.
    Persistent,
}

/// Persistent addressing: what a persistent reference word names.
///
/// The mode fixes the reference ABI generated code targets
/// (`wasmtime_environ::TransactionAddressing`), how a word resolves to an
/// object, the per-Store mutator, what a commit publishes and relocates, the
/// durable GC control format, and how recovery decodes roots. This trait
/// holds the facts and associated types; the hooks are the sub-traits listed
/// in the module docs.
///
/// Not every member is about the word. Component manual M04 4.5 ("Who owns
/// each member") lists, for each fact, type and hook, whether it is
/// addressing proper (the word's facts, codec, resolution and object
/// access) or a neighbouring protocol the mode parameterises (the mutator,
/// commit staging, the Store's extern bridge, the GC record format, in-place
/// homes, recovery staging), and which code consumes it.
///
/// # Implementing
///
/// Provide a unit type that implements this trait and every sub-trait
/// (`CommitAddressing`, `ReferenceAddressing`, `ExternAddressing`,
/// `MutatorAddressing`, `HomeAddressing` with its home `Key`, and
/// `MvccAddressing` and `MvccExternAddressing` in MVCC builds);
/// `ObjectAccessAddressing` is implemented only for the selected mode, in its
/// own module. Assert the checklist beside the impl
/// (`const _: () = assert_complete_addressing::<NewMode>();`,
/// [`CompleteAddressing`]). Name `Components = BuildComponents<Self>`, a
/// recovery staging `Recovery` ([`RecoveryStaging`], `NoRecoveryStaging<Self>`
/// without one), a GC record format `Gc` ([`GcRecordFormat`],
/// `addressing/gc_format.rs`) and a `MovingEpoch` (`NoMovingEpoch` without
/// one). Add a `TransactionAddressingMode` variant for `KIND` with the
/// `const fn` mirrors of `MUTABLE_HOMES`, `OUT_OF_PLACE_HISTORY_IN_RECORDS`,
/// and the format's `GC_WITNESSES_SURVIVORS` and `GC_MOVING_EPOCH`
/// (`components.rs`) and a reference ABI variant; the const asserts after
/// `SelectedAddressing` pin them. `ROOT_SLOT_BYTES` and the GC format's
/// identifiers are durable format facts: a new mode takes values no other
/// mode uses, so a store written under one mode never validates under
/// another. Every mode's GC format must certify survivors somehow
/// (`GC_WITNESSES_SURVIVORS || GC_COPIES_SURVIVORS`, asserted), and
/// compatibility rules 2 and 5 read its facts. Checklist: component manual
/// M04 4.10.
pub(crate) trait Addressing: 'static + Sized + Send + Sync + core::fmt::Debug {
    /// The addressing mode this type stands for.
    const KIND: TransactionAddressingMode;
    /// The mode lets persistent GC relocate a live object while references to
    /// it stay valid (object table: identities are indirect; offsets: only
    /// with the forwarding machinery of `transaction-gc-offset-moving`).
    /// Whether a cycle actually moves objects also needs the collector's
    /// `PersistentCollector::MOVING`. Interleaved marking is a collector
    /// property and deliberately not part of this trait.
    const RELOCATION: bool;
    /// A published record may be one object's home, whose application frame
    /// (object header and payload) commits of an in-place logging scheme
    /// overwrite in place; its outer header and metadata stay immutable. The
    /// object table resolves identities, so no reference records which
    /// version it saw. Offsets name records physically: a home is the
    /// object's only record (design D1: an in-place scheme never publishes an
    /// existing object out of place), so every reference to it names its
    /// current version and its version chain stays a single record.
    const MUTABLE_HOMES: bool;
    /// An object version published *out of place* keeps the version it
    /// replaces as a superseded durable record, which MVCC snapshots older
    /// than the new version read (offsets: the direct chain names physical
    /// records). Object-table builds keep MVCC history in RAM (payload
    /// chains, the in-place version store), so reclaiming or moving a record
    /// never takes a version from a snapshot. Whether a build's snapshots
    /// actually read records also needs out-of-place versions: the derived
    /// `components::derived::SNAPSHOT_HISTORY_IN_RECORDS`.
    const OUT_OF_PLACE_HISTORY_IN_RECORDS: bool;
    /// Width of one root slot in a durable root publication payload
    /// (8: an identity; 16: a physical word and its cached identity, decoded
    /// by `ReferenceAddressing::decode_root_slot`). A durable format fact,
    /// read by recovery's root decoding (`ROOT_OBJECT_REF_BYTES`,
    /// `vm/memory/tmemory/recovery.rs`).
    const ROOT_SLOT_BYTES: usize;

    /// The component bundle this mode's hooks run in: every hook takes
    /// `TransactionStateG<Self::Components>`. It names this mode back, so
    /// state code generic over a bundle `K` passes itself to the hooks of
    /// `K::Addressing`. Each mode's is `BuildComponents<Self>`, the build's
    /// selection of the other components.
    type Components: TransactionComponents<Addressing = Self>;
    /// Per-Store mutator state, kept behind one lock in the transaction state.
    type Mutator: Default + Send + core::fmt::Debug;
    /// Other per-Store mode state (direct commit publication state in offset
    /// addressing, nothing for the object table).
    type StateExt: Default + Send + core::fmt::Debug;

    /// What `prepare_commit` decided; carried across commit retries.
    type PreparedCommit: Send + core::fmt::Debug;
    /// Authority held across an uncertain commit point.
    type CommitAdmission: Send + core::fmt::Debug;
    /// Relocation targets of rewritten edges.
    type Targets;
    /// Chain publication plan handed to the stream publisher.
    type PublicationPlan: Send;
    /// The recovery staging of this mode: what scan recovery stages from the
    /// recovered region and installs after it (`addressing/recovery_staging.rs`).
    /// A neighbouring protocol the mode parameterises, called through
    /// `SelectedRecoveryStaging`; `NoRecoveryStaging<Self>` where the mode
    /// stages nothing.
    type Recovery: RecoveryStaging<Addressing = Self>;
    /// The durable GC record format of this mode: control-record
    /// identifiers, the control envelope's class count, and how a cycle
    /// certifies a survivor (`addressing/gc_format.rs`). A neighbouring
    /// protocol the mode parameterises, read by the GC through
    /// `SelectedGcFormat`.
    type Gc: GcRecordFormat;
    /// The GC moving epoch (`GcRecordFormat::GC_MOVING_EPOCH`): its control
    /// records and the survivor moves a control capture carries.
    /// `NoMovingEpoch` where the epoch is not compiled in.
    type MovingEpoch: super::moving_epoch::GcMovingEpoch;
}

/// The commit side of an addressing mode: classify, admit and validate a
/// commit, relocate the references its commit point rewrites, publish its
/// records, and settle the outcome.
pub(crate) trait CommitAddressing: Addressing {
    /// Classify the commit before any effect; must not mutate durable state.
    fn prepare_commit(
        state: &mut TransactionStateG<Self::Components>,
        objects: &ObjectTable,
    ) -> Result<Self::PreparedCommit>;
    /// Freeze Store attachment until the commit's root fixups finish.
    fn acquire_commit_admission(
        prepared: &Self::PreparedCommit,
        state: &TransactionStateG<Self::Components>,
        runtime: &TransactionRegionRuntime,
    ) -> Result<Option<Self::CommitAdmission>>;
    /// Prove the plan still matches the transaction before publication.
    fn validate_pending_commit(
        prepared: &Self::PreparedCommit,
        state: &TransactionStateG<Self::Components>,
        objects: &ObjectTable,
    ) -> Result<()>;
    /// Prove the plan still matches the prepared publications.
    fn validate_commit(
        prepared: &Self::PreparedCommit,
        state: &TransactionStateG<Self::Components>,
        publications: &[PendingPublication],
        roots: &PersistentRootDelta,
    ) -> Result<()>;
    /// Keep the admission after an uncertain commit point.
    fn retain_quarantined_admission(
        state: &mut TransactionStateG<Self::Components>,
        admission: Option<Self::CommitAdmission>,
    );
    /// Targets the commit point must relocate references to, when it has any.
    fn relocation_targets(
        prepared: &Self::PreparedCommit,
        state: &TransactionStateG<Self::Components>,
        publications: &[PendingPublication],
        markers: &[PendingCommitLogEntry],
    ) -> Result<Option<Self::Targets>>;
    /// Run `publish` with every reference rewritten to `targets` admitted.
    fn publish_relocated<R>(
        store: &mut StoreOpaque,
        targets: &Self::Targets,
        publish: impl FnOnce(&mut TransactionStateG<Self::Components>, &mut ObjectTable) -> Result<R>,
    ) -> Result<R>;
    /// Plan the durable chain of a publication batch, if the mode has one.
    fn prepare_publication_plan(
        state: &mut TransactionStateG<Self::Components>,
        objects: &ObjectTable,
        stream_id: u32,
        txid: u32,
        publications: &[PendingPublication],
    ) -> Result<Option<Self::PublicationPlan>>;
    /// Append a publication batch to the bound stream.
    fn publish_object_publications<S: DurableSink>(
        sink: &mut S,
        stream_id: u32,
        txid: u32,
        plan: Option<Self::PublicationPlan>,
        publications: &[PendingPublication],
    ) -> Result<Vec<PendingCommitLogEntry>>;
    /// Install or quarantine according to the outcome of a publication batch.
    fn settle_publication(
        state: &mut TransactionStateG<Self::Components>,
        publications: &[PendingPublication],
        result: &Result<Vec<PendingCommitLogEntry>>,
    ) -> Result<()>;
    /// Take ownership of the decision once the commit point is durable.
    fn after_commit_lp(state: &mut TransactionStateG<Self::Components>) -> Result<()>;
    /// Retire the publication outcome after the transaction ended.
    fn finish_outcome(state: &mut TransactionStateG<Self::Components>) -> Result<()>;
    /// Retire the publication outcome of an aborted transaction.
    fn abort_outcome(state: &mut TransactionStateG<Self::Components>) -> Result<()>;
    /// Retain escaping volatile objects as roots before commit promotion.
    fn preserve_commit_stack_roots(store: &mut StoreOpaque) -> Result<()>;
}

/// The reference side of an addressing mode: what a reference word is, how it
/// is encoded (in a register and in a durable root slot), and how it resolves
/// to an object identity. No hook takes the Store; the Store's extern bridge
/// is [`ExternAddressing`].
pub(crate) trait ReferenceAddressing: Addressing {
    /// Decode a reference word. The object table has no persistent words:
    /// every object handle is `Volatile`.
    fn classify_ref(raw: u64) -> Result<RefClass>;
    /// The word names a persistent object (never true for the object table).
    #[inline]
    fn is_persistent_ref(raw: u64) -> bool {
        matches!(Self::classify_ref(raw), Ok(RefClass::Persistent))
    }
    /// The word names no transaction object: null, i31 or an extern bridge.
    /// The object table cannot tell extern bridges apart and reports true.
    #[inline]
    fn names_no_object(raw: u64) -> bool {
        matches!(
            Self::classify_ref(raw),
            Ok(RefClass::Null | RefClass::I31(_) | RefClass::Extern(_))
        )
    }
    /// Wrap an object handle as a reference word.
    fn encode_volatile(handle: u32) -> Result<TransactionRefBits>;
    /// Wrap a Store extern bridge handle as a reference word.
    fn encode_extern(handle: u32) -> Result<TransactionRefBits>;
    /// The extern bridge handle a reference word carries, if it is one.
    fn extern_bridge_handle(raw: TransactionRefBits) -> Option<u32>;
    /// The object id cached for a persistent word.
    fn cached_identity(
        state: &mut TransactionStateG<Self::Components>,
        raw: TransactionRefBits,
    ) -> Result<Option<ObjectId>>;
    /// The physical reference word of a persistent object, when it has one.
    fn persistent_reference_for_object(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        object: ObjectId,
    ) -> Result<Option<TransactionRefBits>>;
    /// Resolve an object reference word to its identity.
    fn object_id_for_ref(
        state: &TransactionStateG<Self::Components>,
        objects: &ObjectTable,
        raw: TransactionRefBits,
    ) -> Result<ObjectId>;
    /// The volatile handle of a word read without an attached transaction state.
    fn detached_volatile_handle(raw: TransactionRefBits) -> Result<u32>;
    /// Decode one durable root slot (`Addressing::ROOT_SLOT_BYTES` wide).
    /// `Some` names the physical record the slot points at and the object
    /// identity cached beside it; `None` is a slot that references no object.
    fn decode_root_slot(
        slot: &[u8],
    ) -> Result<Option<(super::direct_address::PersistentDirectRef, super::ObjectId)>>;
    /// A live GC or untyped reference word classified without ambiguity;
    /// `None` leaves it to the ordinary live-reference resolution.
    fn live_ref_value(
        state: Option<&TransactionStateG<Self::Components>>,
        objects: &mut ObjectTable,
        raw: u64,
    ) -> Result<Option<ObjectValue>>;
}

/// The Store's extern bridge of an addressing mode, and the words native
/// exception payloads store. How a Store extern bridge word resolves to a
/// value or to a native extern slot, how a durable extern identity is bound
/// and named, and how a reference word converts to and from the name an
/// exception payload field holds. Every hook takes the Store
/// (`&mut StoreOpaque`), which owns the bridge roots and the durable extern
/// bindings; the word's own codec is [`ReferenceAddressing`].
///
/// # Implementing
///
/// Implement it beside the mode's `ReferenceAddressing` impl (the object
/// table's in this file, offsets' in `addressing/offset.rs`); a mode without
/// bridge words bails from the hooks that read one, as the object table does.
/// State `EXCEPTION_PAYLOAD_CONVERTS` with its generated-code mirror
/// (`wasmtime_environ::TransactionAddressing::exception_payload_converts`),
/// which the assertions after `SelectedAddressing` pin. MVCC builds also
/// require `MvccExternAddressing` (`addressing/mvcc.rs`). Part of
/// [`CompleteAddressing`]; checklist: component manual M04 4.10, step 1.
pub(crate) trait ExternAddressing: Addressing {
    /// A reference word is converted when it enters or leaves a native
    /// exception payload (see `ExternAddressing::exception_payload_word`).
    /// A payload field holds the 32-bit object-table name of the reference,
    /// which no commit, promotion or relocation rewrites, so the commit's root
    /// inventory never needs to see inside an exception object. The object
    /// table's word is that name (false); an offset word is a physical alias
    /// (true). Codegen reads the mirror
    /// `wasmtime_environ::TransactionAddressing::exception_payload_converts`.
    const EXCEPTION_PAYLOAD_CONVERTS: bool;

    /// The value of a Store extern bridge word.
    fn extern_ref_value(store: &mut StoreOpaque, raw: TransactionRefBits) -> Result<ObjectValue>;
    /// The word that stands for a durable extern identity.
    fn extern_raw_for_identity(
        store: &mut StoreOpaque,
        identity: DurableExternIdentity,
        context: &str,
    ) -> Result<TransactionRefBits>;
    /// Refresh the native extern bindings after a native GC may have moved
    /// their referents.
    fn refresh_extern_bindings(store: &mut StoreOpaque) -> Result<()>;
    /// Drop Store extern bridge roots that no inventory root reaches. Only
    /// called at a quiescent transaction boundary.
    fn prune_extern_roots(store: &mut StoreOpaque) -> Result<()>;
    /// The native 32-bit extern slot a Store extern bridge word names.
    fn extern_native_raw(store: &mut StoreOpaque, raw: TransactionRefBits) -> Result<u32>;
    /// Register an explicit durable binding for a native extern.
    fn register_durable_extern(
        store: &mut StoreOpaque,
        raw_gc_ref: u32,
        identity: DurableExternIdentity,
    ) -> Result<()>;
    /// The name a native exception payload field stores for `raw` at `throw`:
    /// null, an i31 immediate, a Store extern bridge handle, or the object's
    /// transaction ref handle. Identity for the object table
    /// (`EXCEPTION_PAYLOAD_CONVERTS` false); generated code calls it only
    /// when the fact is true. The escape mark of a transaction-local object a
    /// payload names is taken for every mode by the `throw_ref` libcall.
    fn exception_payload_word(store: &mut StoreOpaque, raw: TransactionRefBits) -> Result<u32>;
    /// The current reference word for a payload name at catch. A name whose
    /// object is gone (an aborted transaction's object, or one collected while
    /// the exception was held across a quiescent boundary) yields a stale
    /// handle that fails on use, as any stale volatile word does.
    fn exception_payload_ref(store: &mut StoreOpaque, word: u32) -> Result<TransactionRefBits>;
}

/// The per-Store mutator of an addressing mode (`Addressing::Mutator`):
/// its admitted segment and workspace epoch, around safepoints and polls.
pub(crate) trait MutatorAddressing: Addressing {
    /// Enable or disable the mutator for the current Store thread; returns
    /// whether an admitted segment was dropped.
    fn set_mutator_enabled(state: &TransactionStateG<Self::Components>, enabled: bool) -> bool;
    /// Make subsequent builtins skip mutator caching.
    fn suppress_mutator(state: &TransactionStateG<Self::Components>);
    /// Leave the admitted segment at a safepoint.
    fn suspend_mutator_segment(state: &TransactionStateG<Self::Components>) -> Result<bool>;
    /// True when the poll boundary kept an admitted segment in place.
    #[inline(always)]
    fn retain_mutator_segment_at_poll(_state: &TransactionStateG<Self::Components>) -> bool {
        false
    }
    /// Re-enter the segment left at a safepoint.
    fn resume_mutator_segment(state: &TransactionStateG<Self::Components>) -> Result<()>;
    /// Drop cached facts without changing the workspace epoch.
    fn invalidate_mutator(state: &TransactionStateG<Self::Components>);
    /// Start a new workspace epoch.
    fn bump_mutator_workspace(state: &TransactionStateG<Self::Components>);
    /// Reset the workspace epoch and suppression.
    fn reset_mutator_workspace(state: &TransactionStateG<Self::Components>);
    /// Take the read back-off flag (`Visibility::ReadBackoff`) when a
    /// workspace is suspended.
    #[inline(always)]
    fn take_read_backoff(
        _state: &mut TransactionStateG<Self::Components>,
    ) -> ReadBackoffOf<Self::Components> {
        Default::default()
    }
    /// Restore the read back-off flag when a workspace is installed.
    #[inline(always)]
    fn restore_read_backoff(
        _state: &mut TransactionStateG<Self::Components>,
        _backoff: ReadBackoffOf<Self::Components>,
    ) {
    }
    /// Test hook: whether the mutator currently holds an admitted segment.
    /// Read through `TransactionStateG::mutator_segment_active_for_test`
    /// (`state/mutator.rs`) by tests of safepoints, polls and suppression.
    #[cfg(test)]
    fn mutator_segment_active_for_test(state: &TransactionStateG<Self::Components>) -> bool;
    /// Test hook: how many times an admitted segment was handed off at a
    /// boundary since the mutator was created: each `suspend_mutator_segment`
    /// that dropped a segment, plus each poll that kept one in place
    /// (`retain_mutator_segment_at_poll`). Only ever increases.
    #[cfg(test)]
    fn mutator_handoffs_for_test(state: &TransactionStateG<Self::Components>) -> u64;
}

/// A struct field or array element read through a reference word.
pub(crate) enum ObjectFieldRead {
    /// The mode's fast path answered in the builtin's return ABI.
    Abi(ObjectValueAbi),
    /// The ordinary value read.
    Value(ObjectValue),
}

/// Object reads and writes through a reference word, and the mode's read
/// cache ahead of the canonical read of an object id. Only the selected mode
/// implements it (`SelectedAddressing`): each body runs that build's state
/// read paths. Offsets resolve a persistent word against its physical version
/// chain and copy the visible source into the write workspace before a write;
/// the object table resolves every word to its identity and reads through the
/// bounded record cache of its mutator.
///
/// Inlining is an implementation choice: an inlinable trait-impl body
/// exports the state functions it calls, so each impl says why it does or
/// does not inline.
///
/// # Implementing
///
/// Implement it for the new mode in the mode's own module, which is compiled
/// only when the mode is selected (`addressing/offset.rs`; the object
/// table's is module `object_access` of `state/table_mutator.rs`). The
/// assertion after `SelectedAddressing` (`assert_selected_addressing`)
/// requires it of the selected mode. Checklist: component manual M04 4.10,
/// step 1.
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no object reads and writes (`ObjectAccessAddressing`) in this build",
    label = "`ObjectAccessAddressing` is implemented only for `SelectedAddressing`",
    note = "only the selected addressing mode implements `ObjectAccessAddressing`, in the mode's own module (`transaction/addressing/offset.rs`; the object table's in `transaction/state/table_mutator.rs`, module `object_access`), compiled only when the mode is selected",
    note = "call it through `SelectedAddressing`; a new mode implements it in its own module (component manual M04 4.10, step 1)"
)]
pub(crate) trait ObjectAccessAddressing: Addressing {
    /// Before a write through `raw`, make the written object's source part of
    /// the transaction's write workspace.
    fn prepare_write_source(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        raw: TransactionRefBits,
    ) -> Result<()>;
    /// Read a struct field or array element (`ObjectRead::StructField`,
    /// `ObjectRead::ArrayElement`) through `raw`.
    fn read_field(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        raw: TransactionRefBits,
        read: ObjectRead,
    ) -> Result<ObjectFieldRead>;
    /// The length of the array `raw` names.
    fn read_array_len(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        raw: TransactionRefBits,
    ) -> Result<usize>;
    /// Copy `len` elements of the array `src` names from `src_index` into the
    /// array `dst` (resolved to `dst_object`) at `dst_index`.
    fn copy_array_range(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        dst: TransactionRefBits,
        dst_object: ObjectId,
        dst_index: usize,
        src: TransactionRefBits,
        src_index: usize,
        len: usize,
    ) -> Result<()>;
    /// The mode's cached answer for `request` on `object`, after staged and
    /// transaction-local priority; `None` takes the canonical read.
    fn read_cached_object(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        object: ObjectId,
        request: ObjectRead,
    ) -> Result<Option<ObjectReadResult>>;
}

/// How a control capture certifies a survivor whose current record has no
/// committed certificate yet (the record is its ordinary publication).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SurvivorProof {
    /// A witness where it lies (GCIP1): nothing moves.
    Witness,
    /// A physical copy under a committed GCRL2 certificate: the survivor
    /// leaves its application chunk.
    Copy,
}

/// The proof a cycle of `reclamation` gives a survivor, from the GC record
/// format of addressing `A`. A mode that cannot copy always witnesses. A mode with both
/// proofs copies only when the cycle may move survivors.
pub(crate) const fn survivor_proof<A: Addressing>(
    reclamation: super::TransactionGcReclamation,
) -> SurvivorProof {
    if <A::Gc as GcRecordFormat>::GC_WITNESSES_SURVIVORS
        && (!<A::Gc as GcRecordFormat>::GC_COPIES_SURVIVORS || !reclamation.moves_survivors())
    {
        SurvivorProof::Witness
    } else {
        SurvivorProof::Copy
    }
}

/// The in-place home side of an addressing mode (logging schemes with
/// in-place object homes, `LoggingScheme::IN_PLACE_OBJECTS`). Zero logging
/// never reaches these hooks with a home.
pub(crate) trait HomeAddressing: Addressing {
    /// What names an in-place home in the version store: the object identity
    /// (object table) or the home record's location (offsets).
    type Key: super::home_versions::HomeKey;

    /// Whether the committed write of a persistent, already published object
    /// overwrites its home in place (`true`) or publishes a new version out of
    /// place. `commit_promotes` is whether the same commit promotes objects
    /// to persistent storage.
    fn writes_home_in_place(commit_promotes: bool) -> bool;
    /// The mode's own check of an in-place overwrite of the home record at
    /// `header_offset`, beyond the shared identity, length and object-header
    /// checks; `read(offset, len)` reads the region. Runs before the write.
    #[inline(always)]
    fn validate_home_frame(
        _read: &mut dyn FnMut(usize, usize) -> Result<Vec<u8>>,
        _header_offset: usize,
        _record_len: usize,
    ) -> Result<()> {
        Ok(())
    }
    /// Turn the home after-images staged by `ObjectTable::object_home_update`
    /// (references as object identities, the draft encoding) into the
    /// mode's durable record encoding, once the commit's publications are
    /// appended (`markers`): offsets resolve each reference to the physical
    /// word of its target's home, or of the record this commit published for
    /// it. The object table stores identities and has nothing to do.
    #[inline(always)]
    fn finalize_home_updates(
        _state: &mut TransactionStateG<Self::Components>,
        _objects: &mut ObjectTable,
        _publications: &[PendingPublication],
        _markers: &[PendingCommitLogEntry],
        _homes: &mut [super::object_table::ObjectHomeUpdate],
    ) -> Result<()> {
        Ok(())
    }
}

/// Everything a compiled addressing mode implements, as one bound: the
/// checklist of an addressing mode. Every mode compiled into a build (the
/// object table always; offsets in offset builds) implements `Addressing`
/// and each hook sub-trait, and the selected mode also implements
/// `ObjectAccessAddressing`.
///
/// It adds no hooks and no code: a `const _` assertion per compiled mode
/// (`assert_complete_addressing`, after the mode's `impl Addressing`) and
/// one for the selected mode (`assert_selected_addressing`) turn a missing
/// sub-trait into a compile error that names the mode, the missing trait and
/// this checklist.
///
/// # Implementing
///
/// Never implemented by hand: the blanket impl covers every type that
/// implements the sub-traits. A new mode adds
/// `const _: () = assert_complete_addressing::<NewMode>();` beside its
/// `impl Addressing`. Checklist: component manual M04 4.10, step 1.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a complete addressing mode",
    label = "a compiled addressing mode implements every sub-trait of `CompleteAddressing`",
    note = "a mode implements `Addressing`, `CommitAddressing`, `ReferenceAddressing`, `ExternAddressing`, `MutatorAddressing` and `HomeAddressing` (`transaction/addressing.rs`), and `MvccAddressing` and `MvccExternAddressing` in MVCC builds (`transaction/addressing/mvcc.rs`); the `help` above names the missing one",
    note = "checklist: component manual M04 4.10, step 1"
)]
pub(crate) trait CompleteAddressing:
    Addressing
    + CommitAddressing
    + ReferenceAddressing
    + ExternAddressing
    + MutatorAddressing
    + HomeAddressing
    + VisibilityAddressing
{
}

impl<A> CompleteAddressing for A where
    A: Addressing
        + CommitAddressing
        + ReferenceAddressing
        + ExternAddressing
        + MutatorAddressing
        + HomeAddressing
        + VisibilityAddressing
{
}

/// Compile-time check that `A` is a complete addressing mode
/// ([`CompleteAddressing`]); called in a `const _` item per compiled mode.
pub(crate) const fn assert_complete_addressing<A: CompleteAddressing>() {}

/// Compile-time check that `A` can be the selected addressing mode: a
/// complete mode that also implements [`ObjectAccessAddressing`].
pub(crate) const fn assert_selected_addressing<A: CompleteAddressing + ObjectAccessAddressing>() {}

/// Object-table addressing: stable object identities resolved through the
/// object table.
#[derive(Debug)]
pub(crate) struct ObjectTableAddressing;

impl Addressing for ObjectTableAddressing {
    const KIND: TransactionAddressingMode = TransactionAddressingMode::ObjectTable;
    const RELOCATION: bool = true;
    const MUTABLE_HOMES: bool = true;
    const OUT_OF_PLACE_HISTORY_IN_RECORDS: bool = false;
    const ROOT_SLOT_BYTES: usize = 8;

    type Components = super::BuildComponents<Self>;
    type Mutator = super::state::TableMutatorState;
    type StateExt = ();

    type PreparedCommit = ();
    type CommitAdmission = ();
    type Targets = ();
    type PublicationPlan = ();
    type Recovery = NoRecoveryStaging<Self>;
    type Gc = ObjectTableGcFormat;
    type MovingEpoch = super::moving_epoch::NoMovingEpoch;
}

// The object table is compiled into every build: it implements every
// sub-trait (`ObjectAccessAddressing` only where it is selected).
const _: () = assert_complete_addressing::<ObjectTableAddressing>();

impl HomeAddressing for ObjectTableAddressing {
    type Key = ObjectId;

    /// A commit that promotes objects publishes every written object out of
    /// place: a home after-image cannot name an object that has no persistent
    /// identity yet.
    #[inline(always)]
    fn writes_home_in_place(commit_promotes: bool) -> bool {
        !commit_promotes
    }
}

impl CommitAddressing for ObjectTableAddressing {
    #[inline(always)]
    fn prepare_commit(_state: &mut TransactionStateG<Self::Components>, _objects: &ObjectTable) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn acquire_commit_admission(
        _prepared: &(),
        _state: &TransactionStateG<Self::Components>,
        _runtime: &TransactionRegionRuntime,
    ) -> Result<Option<()>> {
        Ok(None)
    }
    #[inline(always)]
    fn validate_pending_commit(
        _prepared: &(),
        _state: &TransactionStateG<Self::Components>,
        _objects: &ObjectTable,
    ) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn validate_commit(
        _prepared: &(),
        _state: &TransactionStateG<Self::Components>,
        _publications: &[PendingPublication],
        _roots: &PersistentRootDelta,
    ) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn retain_quarantined_admission(_state: &mut TransactionStateG<Self::Components>, _admission: Option<()>) {}
    #[inline(always)]
    fn relocation_targets(
        _prepared: &(),
        _state: &TransactionStateG<Self::Components>,
        _publications: &[PendingPublication],
        _markers: &[PendingCommitLogEntry],
    ) -> Result<Option<()>> {
        Ok(None)
    }
    #[inline]
    fn publish_relocated<R>(
        store: &mut StoreOpaque,
        _targets: &(),
        publish: impl FnOnce(&mut TransactionStateG<Self::Components>, &mut ObjectTable) -> Result<R>,
    ) -> Result<R> {
        let (state, objects) = store
            .transaction_state_for_mode_and_object_table_mut::<Self>()
            .context("object-table addressing is not this build's addressing mode")?;
        publish(state, objects)
    }
    #[inline(always)]
    fn prepare_publication_plan(
        _state: &mut TransactionStateG<Self::Components>,
        _objects: &ObjectTable,
        _stream_id: u32,
        _txid: u32,
        _publications: &[PendingPublication],
    ) -> Result<Option<()>> {
        Ok(None)
    }
    #[inline]
    fn publish_object_publications<S: DurableSink>(
        sink: &mut S,
        stream_id: u32,
        txid: u32,
        _plan: Option<()>,
        publications: &[PendingPublication],
    ) -> Result<Vec<PendingCommitLogEntry>> {
        StreamPublisher::new(sink, stream_id, txid)
            .publish_object_publications_before_commit_with_markers(publications)
    }
    #[inline(always)]
    fn settle_publication(
        _state: &mut TransactionStateG<Self::Components>,
        _publications: &[PendingPublication],
        _result: &Result<Vec<PendingCommitLogEntry>>,
    ) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn after_commit_lp(_state: &mut TransactionStateG<Self::Components>) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn finish_outcome(_state: &mut TransactionStateG<Self::Components>) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn abort_outcome(_state: &mut TransactionStateG<Self::Components>) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn preserve_commit_stack_roots(_store: &mut StoreOpaque) -> Result<()> {
        Ok(())
    }
}

impl ReferenceAddressing for ObjectTableAddressing {
    #[inline]
    fn classify_ref(raw: u64) -> Result<RefClass> {
        if raw == 0 {
            Ok(RefClass::Null)
        } else if ObjectTable::is_raw_i31_ref(raw) {
            Ok(RefClass::I31(ObjectTable::decode_raw_i31_ref(raw)?))
        } else {
            Ok(RefClass::Volatile(
                u32::try_from(raw).context("object handle does not fit u32")?,
            ))
        }
    }
    #[inline(always)]
    fn is_persistent_ref(_raw: u64) -> bool {
        false
    }
    #[inline(always)]
    fn names_no_object(_raw: u64) -> bool {
        true
    }
    #[inline(always)]
    fn encode_volatile(handle: u32) -> Result<TransactionRefBits> {
        Ok(handle.into())
    }
    #[inline(always)]
    fn encode_extern(handle: u32) -> Result<TransactionRefBits> {
        Ok(handle.into())
    }
    #[inline(always)]
    fn extern_bridge_handle(raw: TransactionRefBits) -> Option<u32> {
        u32::try_from(raw).ok()
    }
    #[inline(always)]
    fn cached_identity(
        _state: &mut TransactionStateG<Self::Components>,
        _raw: TransactionRefBits,
    ) -> Result<Option<ObjectId>> {
        Ok(None)
    }
    #[inline(always)]
    fn persistent_reference_for_object(
        _state: &mut TransactionStateG<Self::Components>,
        _objects: &mut ObjectTable,
        _object: ObjectId,
    ) -> Result<Option<TransactionRefBits>> {
        Ok(None)
    }
    #[inline]
    fn object_id_for_ref(
        state: &TransactionStateG<Self::Components>,
        objects: &ObjectTable,
        raw: TransactionRefBits,
    ) -> Result<ObjectId> {
        state.object_id_for_volatile_handle(objects, u32::try_from(raw)?)
    }
    #[inline(always)]
    fn detached_volatile_handle(raw: TransactionRefBits) -> Result<u32> {
        Ok(u32::try_from(raw)?)
    }
    fn decode_root_slot(
        _slot: &[u8],
    ) -> Result<Option<(super::direct_address::PersistentDirectRef, super::ObjectId)>> {
        bail!("object-table addressing has no direct root slots")
    }
    #[inline(always)]
    fn live_ref_value(
        _state: Option<&TransactionStateG<Self::Components>>,
        _objects: &mut ObjectTable,
        _raw: u64,
    ) -> Result<Option<ObjectValue>> {
        Ok(None)
    }
}

impl ExternAddressing for ObjectTableAddressing {
    const EXCEPTION_PAYLOAD_CONVERTS: bool = false;

    fn extern_ref_value(_store: &mut StoreOpaque, _raw: TransactionRefBits) -> Result<ObjectValue> {
        bail!("object-table references have no extern bridge words")
    }
    fn extern_raw_for_identity(
        store: &mut StoreOpaque,
        identity: DurableExternIdentity,
        context: &str,
    ) -> Result<TransactionRefBits> {
        let (durable_refs, _, _) = store.transaction_durable_refs_state_and_object_table_mut();
        durable_refs
            .resolve_extern_identity(identity)
            .map(TransactionRefBits::from)
            .with_context(|| format!("{context} durable external identity is not registered"))
    }
    #[inline(always)]
    fn refresh_extern_bindings(_store: &mut StoreOpaque) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn prune_extern_roots(_store: &mut StoreOpaque) -> Result<()> {
        Ok(())
    }
    fn extern_native_raw(_store: &mut StoreOpaque, _raw: TransactionRefBits) -> Result<u32> {
        bail!("object-table references have no extern bridge words")
    }
    #[inline]
    fn register_durable_extern(
        store: &mut StoreOpaque,
        raw_gc_ref: u32,
        identity: DurableExternIdentity,
    ) -> Result<()> {
        let (durable_refs, _, _) = store.transaction_durable_refs_state_and_object_table_mut();
        durable_refs.register_extern_ref(raw_gc_ref, identity)
    }
    #[inline(always)]
    fn exception_payload_word(_store: &mut StoreOpaque, raw: TransactionRefBits) -> Result<u32> {
        Ok(u32::try_from(raw)?)
    }
    #[inline(always)]
    fn exception_payload_ref(_store: &mut StoreOpaque, word: u32) -> Result<TransactionRefBits> {
        Ok(TransactionRefBits::from(word))
    }
}

impl MutatorAddressing for ObjectTableAddressing {
    #[inline]
    fn set_mutator_enabled(state: &TransactionStateG<Self::Components>, enabled: bool) -> bool {
        state.table_set_mutator_enabled(enabled)
    }
    #[inline]
    fn suppress_mutator(state: &TransactionStateG<Self::Components>) {
        state.table_suppress_mutator()
    }
    #[inline]
    fn suspend_mutator_segment(state: &TransactionStateG<Self::Components>) -> Result<bool> {
        state.table_suspend_mutator_segment()
    }
    #[inline]
    fn resume_mutator_segment(state: &TransactionStateG<Self::Components>) -> Result<()> {
        state.table_resume_mutator_segment()
    }
    #[inline]
    fn invalidate_mutator(state: &TransactionStateG<Self::Components>) {
        state.table_invalidate_mutator()
    }
    #[inline]
    fn bump_mutator_workspace(state: &TransactionStateG<Self::Components>) {
        state.table_bump_mutator_workspace()
    }
    #[inline]
    fn reset_mutator_workspace(state: &TransactionStateG<Self::Components>) {
        state.table_reset_mutator_workspace()
    }
    #[inline]
    fn take_read_backoff(
        state: &mut TransactionStateG<Self::Components>,
    ) -> ReadBackoffOf<Self::Components> {
        state.table_take_read_backoff()
    }
    #[inline]
    fn restore_read_backoff(
        state: &mut TransactionStateG<Self::Components>,
        backoff: ReadBackoffOf<Self::Components>,
    ) {
        state.table_restore_read_backoff(backoff)
    }
    #[cfg(test)]
    fn mutator_segment_active_for_test(state: &TransactionStateG<Self::Components>) -> bool {
        state.table_mutator_segment_active_for_test()
    }
    #[cfg(test)]
    fn mutator_handoffs_for_test(state: &TransactionStateG<Self::Components>) -> u64 {
        state.table_mutator_handoffs_for_test()
    }
}

// The build's addressing mode: one arm per mode, first match wins. The
// object table is the default and is compiled into every build; a mode with
// a feature of its own declares its module in its arm. A third mode adds an
// arm (and a first arm rejecting two modes, beside the `build.rs` check:
// component manual M04 4.10, steps 3 and 6).
cfg_select! {
    feature = "transaction-address-offset" => {
        mod offset;
        pub(crate) use offset::PersistentOffset;
        /// The addressing mode selected for this build.
        pub(crate) type SelectedAddressing = PersistentOffset;
    }
    _ => {
        /// The addressing mode selected for this build.
        pub(crate) type SelectedAddressing = ObjectTableAddressing;
    }
}

// The selected mode is complete and has the object reads and writes.
const _: () = assert_selected_addressing::<SelectedAddressing>();

/// The key the selected mode files in-place homes under.
pub(crate) type SelectedHomeKey = <SelectedAddressing as HomeAddressing>::Key;

/// The recovery staging of the selected mode.
pub(crate) type SelectedRecoveryStaging = <SelectedAddressing as Addressing>::Recovery;

// The selected addressing mode must be the one the build components report.
const _: () = assert!(matches!(
    (
        <SelectedAddressing as Addressing>::KIND,
        TransactionBuildComponents::compiled().addressing,
    ),
    (
        TransactionAddressingMode::ObjectTable,
        TransactionAddressingMode::ObjectTable,
    ) | (
        TransactionAddressingMode::PersistentOffset,
        TransactionAddressingMode::PersistentOffset,
    )
));

// The public enum mirrors `MUTABLE_HOMES` for the mode that is not compiled in;
// the selected mode's type agrees.
const _: () = assert!(
    <SelectedAddressing as Addressing>::MUTABLE_HOMES
        == <SelectedAddressing as Addressing>::KIND.mutable_homes()
);
const _: () = assert!(
    <SelectedAddressing as Addressing>::OUT_OF_PLACE_HISTORY_IN_RECORDS
        == <SelectedAddressing as Addressing>::KIND.out_of_place_history_in_records()
);
// Out-of-place history in records and the seal's chain members are the same
// physical property: an out-of-place version keeps its predecessor as an
// addressable record of the object's version chain.
const _: () = assert!(
    <SelectedAddressing as Addressing>::OUT_OF_PLACE_HISTORY_IN_RECORDS
        == <SelectedGcFormat as GcRecordFormat>::GC_CHAIN_MEMBERS
);
// Likewise for the GC facts of compatibility rule 5.
const _: () = assert!(
    <SelectedGcFormat as GcRecordFormat>::GC_WITNESSES_SURVIVORS
        == <SelectedAddressing as Addressing>::KIND.gc_witnesses_survivors()
);
const _: () = assert!(
    <SelectedGcFormat as GcRecordFormat>::GC_MOVING_EPOCH
        == <SelectedAddressing as Addressing>::KIND.gc_moving_epoch()
);
// Every mode has at least one way to certify a survivor.
const _: () = assert!(
    <SelectedGcFormat as GcRecordFormat>::GC_WITNESSES_SURVIVORS
        || <SelectedGcFormat as GcRecordFormat>::GC_COPIES_SURVIVORS
);
// Codegen converts exception payload words exactly when the selected mode's
// fact says so: the generated-code mirror reads the same mode.
const _: () = assert!(
    <SelectedAddressing as ExternAddressing>::EXCEPTION_PAYLOAD_CONVERTS
        == <SelectedAddressing as Addressing>::KIND
            .reference_abi()
            .exception_payload_converts()
);
const _: () = assert!(
    <ObjectTableAddressing as ExternAddressing>::EXCEPTION_PAYLOAD_CONVERTS
        == TransactionAddressingMode::ObjectTable
            .reference_abi()
            .exception_payload_converts()
);

/// The selected build addresses persistent records by physical offset. Runtime
/// branches on this constant replace feature gates in shared code; both arms
/// type-check in every build.
pub(crate) const SELECTED_IS_OFFSET: bool = matches!(
    <SelectedAddressing as Addressing>::KIND,
    TransactionAddressingMode::PersistentOffset
);
