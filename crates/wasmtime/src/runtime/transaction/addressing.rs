//! Persistent addressing modes. A mode names what a persistent reference word
//! denotes and how a read resolves it.
//!
//! [`Addressing`] holds a mode's facts and associated types, among them the
//! mode's reference word `Addressing::Ref` (a [`RefWord`]: [`TableRef`] for
//! the object table, `OffsetRef` for offsets), which every hook takes and
//! returns instead of a raw machine word. Shared code holds the generated-code
//! ABI word (`wasmtime_environ::TransactionRefBits`) and converts at the hook
//! call (`SelectedRef::from_bits`, `RefWord::bits`). A hook group is
//! a *provided type* of the mode (an associated type naming another trait's
//! impl) where a mode can take a shared implementation; otherwise it is a
//! sub-trait the mode implements, split by owner. The sub-traits, each
//! implemented by every mode:
//!
//! | Trait | Hooks |
//! |---|---|
//! | [`ReferenceAddressing`] | decode and encode reference words and durable root slots; resolve identities |
//! | [`ExternAddressing`] | the Store's extern bridge words and durable extern bindings; native exception payload words |
//! | [`MutatorAddressing`] | the per-Store mutator's segment and workspace epoch |
//! | [`ObjectAccessAddressing`] | object reads and writes through a reference word; the mode's read cache ahead of the canonical read |
//! | [`HomeAddressing`] | in-place object homes: the version-store key, which committed writes overwrite a home, and the mode's own check of a home overwrite |
//! | `MvccExternAddressing` (`addressing/mvcc.rs`, MVCC builds) | explicit durable extern bindings |
//!
//! The provided types:
//!
//! | Associated type | Trait | Shared implementation | Hooks |
//! |---|---|---|---|
//! | `Addressing::Commit` | [`CommitStaging`] (`addressing/commit_staging.rs`), and `MvccCommitStaging` in MVCC builds (`addressing/mvcc.rs`) | [`NoCommitStaging`] | classify, admit and validate a commit; relocate at the commit point; publish; settle the outcome; the native graph and committed targets of an MVCC commit |
//! | `Addressing::Recovery` | [`RecoveryStaging`] (`addressing/recovery_staging.rs`) | [`NoRecoveryStaging`] | staged install from a recovered region |
//! | `Addressing::Gc` | [`GcRecordFormat`] (`addressing/gc_format.rs`) | (one format type per mode) | the durable GC record format: control-record identifiers, envelope size, survivor proofs, survivor witness framing |
//! | `Addressing::MovingEpoch` | `GcMovingEpoch` (`moving_epoch.rs`) | `!` (no epoch) | the GC moving epoch's control records and capture moves |
//!
//! The staging traits name their mode as an associated type
//! (`type Addressing`), and the mode names its staging back
//! (`type Commit: CommitStaging<Addressing = Self>`), as the component bundle
//! does (`Addressing::Components`). Callers reach the selected mode's
//! staging through `SelectedCommitStaging` and `SelectedRecoveryStaging`.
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
//! compile error naming the trait and component manual M04 4.10. The
//! provided types need no assertion: `impl Addressing` does not compile
//! without them.

use super::persist::{PendingCommitLogEntry, PendingPublication};
use super::state::TransactionStateG;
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

mod commit_staging;
pub(crate) use commit_staging::{CommitStaging, NoCommitStaging};
mod gc_format;
pub(crate) use gc_format::{
    GcRecordFormat, ObjectTableGcFormat, SelectedGcFormat, SelectedOffsetGcFormat,
};
mod recovery_staging;
pub(crate) use recovery_staging::{NoRecoveryStaging, RecoveryStaging};

// The hooks a mode and its commit staging need only under the selected
// visibility. MVCC builds compile `MvccExternAddressing` and
// `MvccCommitStaging` and require them of every mode and of its
// `Addressing::Commit`; a single-version build requires nothing (two
// blanket-implemented empty traits).
cfg_select! {
    feature = "transaction-mvcc" => {
        mod mvcc;
        pub(crate) use mvcc::{MvccCommitStaging, MvccExternAddressing};
        pub(crate) use mvcc::MvccCommitStaging as VisibilityCommitStaging;
        pub(crate) use mvcc::MvccExternAddressing as VisibilityAddressing;
    }
    _ => {
        /// The addressing hooks the selected visibility needs from every
        /// mode: none in a single-version build (`MvccExternAddressing` in an
        /// MVCC build). Part of [`CompleteAddressing`].
        ///
        /// # Implementing
        ///
        /// Nothing to implement: every type has the blanket impl.
        pub(crate) trait VisibilityAddressing {}
        impl<A: ?Sized> VisibilityAddressing for A {}

        /// The commit-staging hooks the selected visibility needs from every
        /// mode's `Addressing::Commit`: none in a single-version build
        /// (`MvccCommitStaging` in an MVCC build).
        ///
        /// # Implementing
        ///
        /// Nothing to implement: every type has the blanket impl.
        pub(crate) trait VisibilityCommitStaging {}
        impl<C: ?Sized> VisibilityCommitStaging for C {}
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
    /// A Store extern bridge handle (only a mode whose words tag bridges:
    /// `RefWord::TAGS_EXTERN_BRIDGE`, offsets).
    Extern(u32),
    /// A word that names a persistent object by its physical location (only
    /// a mode whose words name persistent objects: `RefWord::NAMES_PERSISTENT`,
    /// offsets).
    Persistent,
}

/// A reference word of one addressing mode (`Addressing::Ref`): the value a
/// transactional reference holds in a register, a global, a table slot or an
/// object field, as a type of its own per mode. Each mode's word is a
/// `#[repr(transparent)]` newtype over its machine word, so it costs nothing
/// at run time; a word of one mode cannot be passed to a hook of another.
///
/// The word's two facts say which offset-only concepts it can carry: a
/// persistent object's location (`NAMES_PERSISTENT`) and a Store extern
/// bridge handle of its own (`TAGS_EXTERN_BRIDGE`). The inline hooks about a
/// concept the word cannot carry are provided (`ReferenceAddressing`), so a
/// mode without the concept writes no stub for them; the provided body fails
/// the build (a post-monomorphization assertion) for a mode whose word has
/// the concept. Three out-of-line hooks stay required (`decode_root_slot`,
/// `ExternAddressing::extern_ref_value`, `extern_native_raw`; see
/// `ExternAddressing`).
///
/// The machine word itself (`Bits`) is the reference ABI that generated code
/// and the libcalls carry. Generated code, Cranelift and `wasmtime_environ`
/// never see the newtype: the runtime converts at the hook call
/// (`from_bits`, `bits`), and the selected mode's `Bits` is
/// `wasmtime_environ::TransactionRefBits` (asserted after
/// `SelectedAddressing`).
///
/// # Implementing
///
/// Declare a `#[repr(transparent)]` newtype with
/// `#[derive(Clone, Copy, Debug, Eq, PartialEq)]` over the mode's ABI word
/// and implement the two conversions and the two facts; name it as the mode's
/// `Addressing::Ref` and add the mode's reference ABI width to
/// `TransactionRefBits` (`crates/environ/src/types.rs`). Checklist:
/// component manual M04 4.10, step 1.
pub(crate) trait RefWord: Copy + Eq + core::fmt::Debug + Send + Sync + 'static {
    /// The machine word of this mode's reference ABI (`u32` for the object
    /// table, `u64` for offsets), as generated code and the libcalls pass it.
    type Bits: Copy + Eq + core::fmt::Debug;

    /// A word can name a persistent object by its physical location
    /// (`RefClass::Persistent`). False for the object table, which names
    /// every object through a volatile handle and resolves its identity:
    /// then no word has a cached identity or a persistent reference word, and
    /// the hooks for them are provided (`ReferenceAddressing::cached_identity`,
    /// `persistent_reference_for_object`, `live_ref_value`), and
    /// `ReferenceAddressing::is_persistent_ref` is false without decoding.
    const NAMES_PERSISTENT: bool;
    /// A Store extern bridge handle has a word of its own, which
    /// `ReferenceAddressing::classify_ref` tells apart from an object handle
    /// (`RefClass::Extern`). False for the object table, whose bridge word is
    /// the bridge handle itself: then no word classifies as a bridge, so
    /// `ReferenceAddressing::names_no_object` cannot rule one out and is true
    /// for every word.
    const TAGS_EXTERN_BRIDGE: bool;

    /// The word that `bits` holds. Every bit pattern is a word; a pattern the
    /// mode does not use is rejected when it is decoded
    /// (`ReferenceAddressing::classify_ref`).
    fn from_bits(bits: Self::Bits) -> Self;
    /// The machine word of this reference word.
    fn bits(self) -> Self::Bits;
}

/// The object table's reference word: a 32-bit object-table name (null, an
/// i31 immediate, or an object or Store extern bridge handle). It never names
/// a persistent record, so it has no wider form.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TableRef(u32);

impl RefWord for TableRef {
    type Bits = u32;
    const NAMES_PERSISTENT: bool = false;
    const TAGS_EXTERN_BRIDGE: bool = false;

    #[inline(always)]
    fn from_bits(bits: u32) -> Self {
        Self(bits)
    }
    #[inline(always)]
    fn bits(self) -> u32 {
        self.0
    }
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
/// (`ReferenceAddressing`, `ExternAddressing`, `MutatorAddressing`,
/// `HomeAddressing` with its home `Key`, and `MvccExternAddressing` in MVCC
/// builds); `ObjectAccessAddressing` is implemented only for the selected
/// mode, in its own module. Assert the checklist beside the impl
/// (`const _: () = assert_complete_addressing::<NewMode>();`,
/// [`CompleteAddressing`]). Name `Components = BuildComponents<Self>`, a
/// commit staging `Commit` ([`CommitStaging`], `NoCommitStaging<Self>`
/// without one; it also implements `MvccCommitStaging` in MVCC builds), a
/// recovery staging `Recovery` ([`RecoveryStaging`], `NoRecoveryStaging<Self>`
/// without one), a GC record format `Gc` ([`GcRecordFormat`],
/// `addressing/gc_format.rs`) and a `MovingEpoch` (`!` without one). Add a
/// `TransactionAddressingMode` variant for `KIND` with the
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
    /// `components::derived::SNAPSHOT_HISTORY_IN_RECORDS`. The chain's roots
    /// are promotions' durable births, so this fact also selects rule B (an
    /// aborted or crashed promotion's birth is garbage) and its counters in
    /// every logging scheme (`direct_chain::RULE_B`).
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
    /// The reference word of this mode ([`RefWord`]): what every reference
    /// hook takes and returns. Its `Bits` is the mode's reference ABI word.
    type Ref: RefWord;
    /// Per-Store mutator state, kept behind one lock in the transaction state.
    type Mutator: Default + Send + core::fmt::Debug;
    /// Other per-Store mode state (direct commit publication state in offset
    /// addressing, nothing for the object table).
    type StateExt: Default + Send + core::fmt::Debug;

    /// The commit staging of this mode: how a commit is classified, admitted,
    /// validated, relocated, published and settled
    /// (`addressing/commit_staging.rs`). A neighbouring protocol the mode
    /// parameterises, called through `SelectedCommitStaging`;
    /// `NoCommitStaging<Self>` where the mode stages nothing. In MVCC builds
    /// it also carries the MVCC commit hooks (`VisibilityCommitStaging`).
    type Commit: CommitStaging<Addressing = Self> + VisibilityCommitStaging;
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
    /// `!` where the epoch is not compiled in.
    type MovingEpoch: super::moving_epoch::GcMovingEpoch;
}

/// The reference side of an addressing mode: what a reference word is, how it
/// is encoded (in a register and in a durable root slot), and how it resolves
/// to an object identity. No hook takes the Store; the Store's extern bridge
/// is [`ExternAddressing`].
///
/// # Implementing
///
/// Every mode implements it beside its `impl Addressing`; provide the codec
/// and resolution hooks. `is_persistent_ref` and `names_no_object` are
/// provided for every mode. The resolution hooks about persistent words
/// (`cached_identity`, `persistent_reference_for_object`, `live_ref_value`)
/// are provided only for a mode whose word never names a persistent object
/// (`RefWord::NAMES_PERSISTENT` false); a mode whose word does implements
/// them, or the provided body's assertion fails the build where the hook is
/// called. `decode_root_slot` stays required (a mode without physical root
/// slots bails, as the object table does) for the layout reason given on
/// `ExternAddressing`. Required by `CompleteAddressing`. Checklist: component manual
/// M04 4.10 step 1.
pub(crate) trait ReferenceAddressing: Addressing {
    /// Decode a reference word. The object table has no persistent words:
    /// every object handle is `Volatile`.
    fn classify_ref(raw: Self::Ref) -> Result<RefClass>;
    /// The word names a persistent object. False without decoding for a
    /// mode whose words never name one (`RefWord::NAMES_PERSISTENT`).
    #[inline]
    fn is_persistent_ref(raw: Self::Ref) -> bool {
        <Self::Ref as RefWord>::NAMES_PERSISTENT
            && matches!(Self::classify_ref(raw), Ok(RefClass::Persistent))
    }
    /// The word names no transaction object: null, i31 or an extern bridge.
    /// A mode whose words cannot tell a bridge from an object handle
    /// (`RefWord::TAGS_EXTERN_BRIDGE` false: the object table) cannot rule a
    /// bridge out and reports true for every word.
    #[inline]
    fn names_no_object(raw: Self::Ref) -> bool {
        !<Self::Ref as RefWord>::TAGS_EXTERN_BRIDGE
            || matches!(
                Self::classify_ref(raw),
                Ok(RefClass::Null | RefClass::I31(_) | RefClass::Extern(_))
            )
    }
    /// Wrap an object handle as a reference word.
    fn encode_volatile(handle: u32) -> Result<Self::Ref>;
    /// Wrap a Store extern bridge handle as a reference word.
    fn encode_extern(handle: u32) -> Result<Self::Ref>;
    /// The extern bridge handle a reference word carries, if it is one.
    fn extern_bridge_handle(raw: Self::Ref) -> Option<u32>;
    /// The object id cached for a persistent word. Provided for a mode
    /// whose words never name a persistent object: no word has one.
    #[inline(always)]
    fn cached_identity(
        _state: &mut TransactionStateG<Self::Components>,
        _raw: Self::Ref,
    ) -> Result<Option<ObjectId>> {
        const { assert_no_persistent_words::<Self::Ref>() };
        Ok(None)
    }
    /// The physical reference word of a persistent object, when it has one.
    /// Provided for a mode whose words never name a persistent object: no
    /// object has one.
    #[inline(always)]
    fn persistent_reference_for_object(
        _state: &mut TransactionStateG<Self::Components>,
        _objects: &mut ObjectTable,
        _object: ObjectId,
    ) -> Result<Option<Self::Ref>> {
        const { assert_no_persistent_words::<Self::Ref>() };
        Ok(None)
    }
    /// Resolve an object reference word to its identity.
    fn object_id_for_ref(
        state: &TransactionStateG<Self::Components>,
        objects: &ObjectTable,
        raw: Self::Ref,
    ) -> Result<ObjectId>;
    /// The volatile handle of a word read without an attached transaction state.
    fn detached_volatile_handle(raw: Self::Ref) -> Result<u32>;
    /// Decode one durable root slot (`Addressing::ROOT_SLOT_BYTES` wide).
    /// `Some` names the physical record the slot points at and the object
    /// identity cached beside it; `None` is a slot that references no object.
    /// Required even of a mode whose words never name a persistent object
    /// (the object table bails): see the trait's `# Implementing`.
    fn decode_root_slot(
        slot: &[u8],
    ) -> Result<Option<(super::direct_address::PersistentDirectRef, super::ObjectId)>>;
    /// A live GC or untyped reference word classified without ambiguity;
    /// `None` leaves it to the ordinary live-reference resolution. Provided
    /// for a mode whose words never name a persistent object, which leaves
    /// every word to that resolution.
    #[inline(always)]
    fn live_ref_value(
        _state: Option<&TransactionStateG<Self::Components>>,
        _objects: &mut ObjectTable,
        _raw: Self::Ref,
    ) -> Result<Option<ObjectValue>> {
        const { assert_no_persistent_words::<Self::Ref>() };
        Ok(None)
    }
}

/// Compile-time check behind the `ReferenceAddressing` hooks provided for a
/// mode whose words never name a persistent object: evaluated where such a
/// provided body is compiled for a mode, it fails the build if the mode's
/// word can name one (`RefWord::NAMES_PERSISTENT`), which then implements
/// the hook itself. A post-monomorphization check: `cargo build` reports it
/// where the hook is called, `cargo check` does not evaluate it.
const fn assert_no_persistent_words<R: RefWord>() {
    assert!(
        !R::NAMES_PERSISTENT,
        "a mode whose reference word names persistent objects implements this ReferenceAddressing hook"
    );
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
/// table's in this file, offsets' in `addressing/offset.rs`). A mode whose
/// words do not tag bridges (`RefWord::TAGS_EXTERN_BRIDGE` false) bails from
/// the hooks that read a bridge word (`extern_ref_value`,
/// `extern_native_raw`), as the object table does. They stay required, not
/// provided: the object table's bodies are out of line, so offset builds
/// compile them too, and dropping them from those builds moved the Zero
/// offset builds' code layout enough to slow the warm offset reads by 6-8% on
/// Selene (branch `experiment/ref-word-stub-defaults-2026-11-22`; component
/// manual M04 4.5).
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

    /// The value of a Store extern bridge word. Required even of a mode
    /// whose words do not tag bridges (the object table bails): see the
    /// trait's `# Implementing`.
    fn extern_ref_value(store: &mut StoreOpaque, raw: Self::Ref) -> Result<ObjectValue>;
    /// The word that stands for a durable extern identity.
    fn extern_raw_for_identity(
        store: &mut StoreOpaque,
        identity: DurableExternIdentity,
        context: &str,
    ) -> Result<Self::Ref>;
    /// Refresh the native extern bindings after a native GC may have moved
    /// their referents.
    fn refresh_extern_bindings(store: &mut StoreOpaque) -> Result<()>;
    /// Drop Store extern bridge roots that no inventory root reaches. Only
    /// called at a quiescent transaction boundary.
    fn prune_extern_roots(store: &mut StoreOpaque) -> Result<()>;
    /// The native 32-bit extern slot a Store extern bridge word names.
    /// Required even of a mode whose words do not tag bridges (the object
    /// table bails): see the trait's `# Implementing`.
    fn extern_native_raw(store: &mut StoreOpaque, raw: Self::Ref) -> Result<u32>;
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
    fn exception_payload_word(store: &mut StoreOpaque, raw: Self::Ref) -> Result<u32>;
    /// The current reference word for a payload name at catch. A name whose
    /// object is gone (an aborted transaction's object, or one collected while
    /// the exception was held across a quiescent boundary) yields a stale
    /// handle that fails on use, as any stale volatile word does.
    fn exception_payload_ref(store: &mut StoreOpaque, word: u32) -> Result<Self::Ref>;
}

/// The per-Store mutator of an addressing mode (`Addressing::Mutator`):
/// its admitted segment and workspace epoch, around safepoints and polls.
///
/// # Implementing
///
/// Every mode implements it; its hooks act on the mode's `Addressing::Mutator`.
/// The bundle bounds its mode by it, and generic state code
/// (`state/mutator.rs`) calls it. A
/// mode with no read back-off keeps the provided `take_read_backoff` and
/// `restore_read_backoff`. Required by `CompleteAddressing`. Checklist:
/// component manual M04 4.10 steps 1 and 2.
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
        raw: Self::Ref,
    ) -> Result<()>;
    /// Read a struct field or array element (`ObjectRead::StructField`,
    /// `ObjectRead::ArrayElement`) through `raw`.
    fn read_field(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        raw: Self::Ref,
        read: ObjectRead,
    ) -> Result<ObjectFieldRead>;
    /// The length of the array `raw` names.
    fn read_array_len(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        raw: Self::Ref,
    ) -> Result<usize>;
    /// Copy `len` elements of the array `src` names from `src_index` into the
    /// array `dst` (resolved to `dst_object`) at `dst_index`.
    fn copy_array_range(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        dst: Self::Ref,
        dst_object: ObjectId,
        dst_index: usize,
        src: Self::Ref,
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
///
/// # Implementing
///
/// Every mode implements it: name the version store's `Key` (a `HomeKey`)
/// and state `writes_home_in_place`; override `validate_home_frame` and
/// `finalize_home_updates` if the mode checks or rewrites a home frame
/// (offsets do). Required by `CompleteAddressing`. Checklist: component
/// manual M04 4.10 steps 1 and 2.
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
    note = "a mode implements `Addressing`, `ReferenceAddressing`, `ExternAddressing`, `MutatorAddressing` and `HomeAddressing` (`transaction/addressing.rs`), and `MvccExternAddressing` in MVCC builds (`transaction/addressing/mvcc.rs`); the `help` above names the missing one",
    note = "commit and recovery staging are the provided types `Addressing::Commit` and `Addressing::Recovery` (`NoCommitStaging<Self>` and `NoRecoveryStaging<Self>` for a mode that stages nothing)",
    note = "checklist: component manual M04 4.10, step 1"
)]
pub(crate) trait CompleteAddressing:
    Addressing
    + ReferenceAddressing
    + ExternAddressing
    + MutatorAddressing
    + HomeAddressing
    + VisibilityAddressing
{
}

impl<A> CompleteAddressing for A where
    A: Addressing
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
    const MUTABLE_HOMES: bool = true;
    const OUT_OF_PLACE_HISTORY_IN_RECORDS: bool = false;
    const ROOT_SLOT_BYTES: usize = 8;

    type Components = super::BuildComponents<Self>;
    type Ref = TableRef;
    type Mutator = super::state::TableMutatorState;
    type StateExt = ();

    type Commit = NoCommitStaging<Self>;
    type Recovery = NoRecoveryStaging<Self>;
    type Gc = ObjectTableGcFormat;
    type MovingEpoch = !;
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

impl ReferenceAddressing for ObjectTableAddressing {
    // A `TableRef` is 32 bits wide: an object handle always fits, so the
    // hooks below have no narrowing conversion to fail.
    #[inline]
    fn classify_ref(raw: TableRef) -> Result<RefClass> {
        let handle = raw.bits();
        let raw = u64::from(handle);
        if raw == 0 {
            Ok(RefClass::Null)
        } else if ObjectTable::is_raw_i31_ref(raw) {
            Ok(RefClass::I31(ObjectTable::decode_raw_i31_ref(raw)?))
        } else {
            Ok(RefClass::Volatile(handle))
        }
    }
    #[inline(always)]
    fn encode_volatile(handle: u32) -> Result<TableRef> {
        Ok(TableRef(handle))
    }
    #[inline(always)]
    fn encode_extern(handle: u32) -> Result<TableRef> {
        Ok(TableRef(handle))
    }
    #[inline(always)]
    fn extern_bridge_handle(raw: TableRef) -> Option<u32> {
        Some(raw.bits())
    }
    #[inline]
    fn object_id_for_ref(
        state: &TransactionStateG<Self::Components>,
        objects: &ObjectTable,
        raw: TableRef,
    ) -> Result<ObjectId> {
        state.object_id_for_volatile_handle(objects, raw.bits())
    }
    #[inline(always)]
    fn detached_volatile_handle(raw: TableRef) -> Result<u32> {
        Ok(raw.bits())
    }
    fn decode_root_slot(
        _slot: &[u8],
    ) -> Result<Option<(super::direct_address::PersistentDirectRef, super::ObjectId)>> {
        bail!("object-table addressing has no direct root slots")
    }
}

impl ExternAddressing for ObjectTableAddressing {
    const EXCEPTION_PAYLOAD_CONVERTS: bool = false;

    fn extern_ref_value(_store: &mut StoreOpaque, _raw: TableRef) -> Result<ObjectValue> {
        bail!("object-table references have no extern bridge words")
    }
    fn extern_raw_for_identity(
        store: &mut StoreOpaque,
        identity: DurableExternIdentity,
        context: &str,
    ) -> Result<TableRef> {
        let (durable_refs, _, _) = store.transaction_durable_refs_state_and_object_table_mut();
        durable_refs
            .resolve_extern_identity(identity)
            .map(TableRef)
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
    fn extern_native_raw(_store: &mut StoreOpaque, _raw: TableRef) -> Result<u32> {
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
    fn exception_payload_word(_store: &mut StoreOpaque, raw: TableRef) -> Result<u32> {
        Ok(raw.bits())
    }
    #[inline(always)]
    fn exception_payload_ref(_store: &mut StoreOpaque, word: u32) -> Result<TableRef> {
        Ok(TableRef(word))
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

/// The reference word of the selected mode.
pub(crate) type SelectedRef = <SelectedAddressing as Addressing>::Ref;

/// Compile-time check that `A`'s reference word carries the generated-code
/// reference ABI word (`wasmtime_environ::TransactionRefBits`), so shared
/// code converts between the two with `RefWord::from_bits` and
/// `RefWord::bits`; called for the selected mode.
pub(crate) const fn assert_reference_abi<A: Addressing<Ref: RefWord<Bits = TransactionRefBits>>>() {
}

// The selected mode's word is the ABI word, wrapped; every word is a
// transparent newtype of the same size.
const _: () = assert_reference_abi::<SelectedAddressing>();
const _: () =
    assert!(core::mem::size_of::<SelectedRef>() == core::mem::size_of::<TransactionRefBits>());
const _: () = assert!(core::mem::size_of::<TableRef>() == core::mem::size_of::<u32>());

/// The key the selected mode files in-place homes under.
pub(crate) type SelectedHomeKey = <SelectedAddressing as HomeAddressing>::Key;

/// The commit staging of the selected mode.
pub(crate) type SelectedCommitStaging = <SelectedAddressing as Addressing>::Commit;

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
