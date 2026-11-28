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
use super::{ObjectId, ObjectTable, TransactionAddressingMode, TransactionComponents};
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
        /// MVCC builds: the commit-staging hooks MVCC needs are
        /// [`MvccCommitStaging`], required of every `Addressing::Commit`
        /// through this name. See the single-version definition for the role.
        pub(crate) use mvcc::MvccCommitStaging as VisibilityCommitStaging;
        /// MVCC builds: the addressing hooks MVCC needs are
        /// [`MvccExternAddressing`], required of every compiled mode through
        /// [`CompleteAddressing`] under this name.
        pub(crate) use mvcc::MvccExternAddressing as VisibilityAddressing;
    }
    _ => {
        /// The addressing hooks the selected visibility needs from every
        /// mode, as one name the shared bounds can use without a cfg: none in
        /// a single-version build (this empty trait), `MvccExternAddressing`
        /// in an MVCC build (a re-export under this name, chosen by the
        /// `transaction-mvcc` feature in this `cfg_select!`).
        ///
        /// No hooks and no callers: its only uses are as a supertrait of
        /// [`CompleteAddressing`] and in that trait's blanket impl, so the
        /// `assert_complete_addressing` / `assert_selected_addressing` const
        /// checks require the MVCC hooks of a mode exactly when MVCC is
        /// compiled. Implemented by every type through the blanket impl below;
        /// there is no `Selected*` alias (the selected mode is
        /// `SelectedAddressing`). Under MVCC the implementors are
        /// `ObjectTableAddressing` and, in offset builds, `PersistentOffset`.
        /// Manual M04 4.5.
        ///
        /// # Implementing
        ///
        /// Nothing to implement in a single-version build: every type has the
        /// blanket impl. A new mode in an MVCC build implements
        /// `MvccExternAddressing` (`addressing/mvcc.rs`); a new visibility
        /// that needs addressing hooks of its own adds an arm here that
        /// re-exports its hook trait under this name.
        pub(crate) trait VisibilityAddressing {}
        /// Single-version builds (no `transaction-mvcc`): every type is a
        /// `VisibilityAddressing`, so `CompleteAddressing` asks no MVCC hooks
        /// of a mode. In MVCC builds this impl does not exist; the name is
        /// `MvccExternAddressing`, which each mode implements in
        /// `addressing/mvcc.rs`.
        impl<A: ?Sized> VisibilityAddressing for A {}

        /// The commit-staging hooks the selected visibility needs from every
        /// mode's `Addressing::Commit`, as one name the `Addressing::Commit`
        /// bound can use without a cfg: none in a single-version build (this
        /// empty trait), `MvccCommitStaging` in an MVCC build (a re-export
        /// under this name, chosen by the `transaction-mvcc` feature).
        ///
        /// No hooks and no callers: its only use is the bound
        /// `type Commit: CommitStaging<Addressing = Self> + VisibilityCommitStaging`
        /// on [`Addressing`], which makes a mode's staging type carry the MVCC
        /// terminal-commit hooks exactly when MVCC is compiled. Implemented by
        /// every type through the blanket impl below; the build's staging is
        /// `SelectedCommitStaging`. Under MVCC the implementors are
        /// `NoCommitStaging<A>` (object table) and, in offset builds,
        /// `DirectCommitStaging`. Manual M04 4.5, M02 2.3.6.
        ///
        /// # Implementing
        ///
        /// Nothing to implement in a single-version build: every type has the
        /// blanket impl. A new staging type in an MVCC build implements
        /// `MvccCommitStaging` (`addressing/mvcc.rs`); a new visibility with
        /// its own commit-staging hooks re-exports them under this name.
        pub(crate) trait VisibilityCommitStaging {}
        /// Single-version builds (no `transaction-mvcc`): every type is a
        /// `VisibilityCommitStaging`, so the `Addressing::Commit` bound asks
        /// no MVCC commit hooks of a staging type. In MVCC builds this impl
        /// does not exist; the name is `MvccCommitStaging`, implemented for
        /// `NoCommitStaging<A>` and `DirectCommitStaging` in
        /// `addressing/mvcc.rs`.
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
/// Implemented by [`TableRef`] (object table, `u32`) and `OffsetRef`
/// (offsets, `u64`, `addressing/offset.rs`); the selected mode's word is
/// [`SelectedRef`]. Shared code (the libcalls, `state.rs`, `store.rs`,
/// `promotion.rs`, recovery) wraps a raw word with `SelectedRef::from_bits`
/// right before a hook call and unwraps a hook's result with `bits`. M04 4.5
/// ("Reference words").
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
    /// The selected mode's `Bits` must be `wasmtime_environ::TransactionRefBits`
    /// ([`assert_reference_abi`]), and each word has the size of its `Bits`
    /// (a `size_of` assertion beside each word type).
    type Bits: Copy + Eq + core::fmt::Debug;

    /// A word can name a persistent object by its physical location
    /// (`RefClass::Persistent`). False for the object table, which names
    /// every object through a volatile handle and resolves its identity:
    /// then no word has a cached identity or a persistent reference word, and
    /// the hooks for them are provided (`ReferenceAddressing::cached_identity`,
    /// `persistent_reference_for_object`, `live_ref_value`), and
    /// `ReferenceAddressing::is_persistent_ref` is false without decoding.
    /// True for `OffsetRef`. Also read by `assert_no_persistent_words`
    /// (the provided hooks' build check) and by
    /// `validate_transaction_snapshot_word` (`mvcc/domains.rs`), which
    /// rejects a physical word in an MVCC object snapshot only when it is true.
    const NAMES_PERSISTENT: bool;
    /// A Store extern bridge handle has a word of its own, which
    /// `ReferenceAddressing::classify_ref` tells apart from an object handle
    /// (`RefClass::Extern`). False for the object table, whose bridge word is
    /// the bridge handle itself: then no word classifies as a bridge, so
    /// `ReferenceAddressing::names_no_object` cannot rule one out and is true
    /// for every word. True for `OffsetRef`. Also read by
    /// `validate_transaction_snapshot_word` (`mvcc/domains.rs`), which rejects
    /// a bridge word in an MVCC extern snapshot only when it is true.
    const TAGS_EXTERN_BRIDGE: bool;

    /// The word that `bits` holds. Every bit pattern is a word; a pattern the
    /// mode does not use is rejected when it is decoded
    /// (`ReferenceAddressing::classify_ref`). Called as
    /// `SelectedRef::from_bits(raw)` wherever shared code hands a raw ABI word
    /// to a hook. Both impls are an `#[inline(always)]` wrap, so it costs
    /// nothing.
    fn from_bits(bits: Self::Bits) -> Self;
    /// The machine word of this reference word, unchanged
    /// (`R::from_bits(w.bits()) == w`). Shared code calls it to return a
    /// hook's word to generated code, a libcall result or a snapshot (for
    /// example `encode_volatile(h).map(RefWord::bits)`).
    fn bits(self) -> Self::Bits;
}

/// The object table's reference word ([`RefWord`], `Addressing::Ref` of
/// [`ObjectTableAddressing`]): a 32-bit object-table name, which is null
/// (0), an i31 immediate, or a handle (an object's transaction ref handle or
/// a Store extern bridge handle, which the word cannot tell apart).
///
/// **Selected by:** the default build (no `transaction-address-offset`),
/// as [`SelectedRef`]; compiled into every build.
///
/// **Compared with siblings:** `OffsetRef` (offsets) is a 64-bit tagged
/// word that can name a persistent record's physical location and tags
/// bridge handles. `TableRef` never names a record (`NAMES_PERSISTENT` and
/// `TAGS_EXTERN_BRIDGE` false): every object is named by a handle and
/// resolved to its identity, so a persistent object's word survives moves
/// and commits unchanged, at the cost of a handle lookup on every use.
///
/// **State:** field `0`, the `u32` word as generated code and the libcalls
/// carry it (`TransactionRefBits` in object-table builds); every bit pattern
/// is a word.
///
/// **Hot path:** a zero-cost `#[repr(transparent)]` wrap (`from_bits`,
/// `bits` are `#[inline(always)]`); on the default Zero build.
///
/// Manual: M04 4.5 (Addressing component, "Reference words").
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
/// Implemented by [`ObjectTableAddressing`] (compiled into every build) and
/// `PersistentOffset` (`addressing/offset.rs`, `transaction-address-offset`
/// builds); [`SelectedAddressing`] is the build's mode, and dispatch is
/// static. No caller holds a value: the component bundle names the mode
/// (`TransactionComponents::Addressing`), generic state code calls
/// `K::Addressing::hook(..)`, and shared code calls
/// `SelectedAddressing::hook(..)` or branches on [`SELECTED_IS_OFFSET`].
/// The `const _` assertions after `SelectedAddressing` pin the facts to
/// their public mirrors on `TransactionAddressingMode`, so the
/// compatibility matrix and the runtime agree.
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
    /// The public [`TransactionAddressingMode`] variant this type stands for
    /// (`ObjectTable`, `PersistentOffset`). Read by
    /// `TransactionBuildComponents::compiled` (so `validate` rejects a
    /// requirement naming another mode), by `config.rs`, which derives the
    /// generated-code reference ABI (`Tunables::transaction_addressing`) from
    /// it, by [`SELECTED_IS_OFFSET`], and by the GC control decoder, which
    /// accepts wire class 11 (chain members) only for `PersistentOffset`
    /// (`persist/gc_control.rs`). The fact mirrors are matched on it.
    const KIND: TransactionAddressingMode;
    /// A published record may be one object's home, whose application frame
    /// (object header and payload) commits of an in-place logging scheme
    /// overwrite in place; its outer header and metadata stay immutable. The
    /// object table resolves identities, so no reference records which
    /// version it saw. Offsets name records physically: a home is the
    /// object's only record (design D1: an in-place scheme never publishes an
    /// existing object out of place), so every reference to it names its
    /// current version and its version chain stays a single record. True for
    /// both modes. Compatibility rule 2 reads it through the mirror
    /// `TransactionAddressingMode::mutable_homes`: Undo and Redo logging
    /// (`LoggingScheme::IN_PLACE_OBJECTS`) are refused for a mode where it is
    /// false.
    const MUTABLE_HOMES: bool;
    /// An object version published *out of place* keeps the version it
    /// replaces as a superseded durable record, which MVCC snapshots older
    /// than the new version read (offsets: the direct chain names physical
    /// records). Object-table builds keep MVCC history in RAM (payload
    /// chains, the in-place version store), so reclaiming or moving a record
    /// never takes a version from a snapshot. Whether a build's snapshots
    /// actually read records also needs out-of-place versions: the derived
    /// `components::derived::IMMUTABLE_VERSION_RECORDS`, which also lets the
    /// offset read fast paths cache record bytes. The chain's roots
    /// are promotions' durable births, so this fact also selects rule B (an
    /// aborted or crashed promotion's birth is garbage) and its counters in
    /// every logging scheme (`direct_chain::RULE_B`). False for the object
    /// table, true for offsets. The other reader is the derived fact
    /// `HOMES_NEED_IN_PLACE_LOG` (in-place homes then require a log that
    /// overwrites homes; `components/derived.rs`); an assertion after
    /// `SelectedAddressing` keeps it equal to the GC format's
    /// `GcRecordFormat::GC_CHAIN_MEMBERS`.
    const OUT_OF_PLACE_HISTORY_IN_RECORDS: bool;
    /// Width of one root slot in a durable root publication payload
    /// (8: an identity; 16: a physical word and its cached identity, decoded
    /// by `ReferenceAddressing::decode_root_slot`). A durable format fact,
    /// read by recovery's root decoding (`ROOT_OBJECT_REF_BYTES`,
    /// `vm/memory/tmemory/recovery.rs`, and the root checks of
    /// `recovery/nonobject_metadata/validation.rs`): the exact length of a
    /// global's root payload and the stride of a table's.
    const ROOT_SLOT_BYTES: usize;

    /// The component bundle this mode's hooks run in: every hook takes
    /// `TransactionStateG<Self::Components>`. It names this mode back, so
    /// state code generic over a bundle `K` passes itself to the hooks of
    /// `K::Addressing`. Each mode's is `BuildComponents<Self>`, the build's
    /// selection of the other components.
    type Components: TransactionComponents<Addressing = Self>;
    /// The reference word of this mode ([`RefWord`]): what every reference
    /// hook takes and returns. Its `Bits` is the mode's reference ABI word.
    /// [`TableRef`] for the object table, `OffsetRef` for offsets; the
    /// selected mode's is [`SelectedRef`].
    type Ref: RefWord;
    /// Per-Store mutator state, kept behind one lock in the transaction state
    /// (`TransactionStateG::mutator`, a `std::sync::Mutex`) and changed only
    /// through the [`MutatorAddressing`] hooks. `TableMutatorState`
    /// (`state/table_mutator.rs`: the admitted segment, the bounded record
    /// cache and the read back-off) for the object table, `DirectMutatorState`
    /// (`state/direct_mutator.rs`) for offsets. Starts as `Default`.
    type Mutator: Default + Send + core::fmt::Debug;
    /// Other per-Store mode state, the field `TransactionStateG::ext`, read and
    /// written only by the mode's own state code: `()` for the object table,
    /// `DirectStateExt` for offsets (the direct commit's chain publication,
    /// chain bases and source pins, a quarantined commit admission, and the
    /// exception-payload identity memo).
    type StateExt: Default + Send + core::fmt::Debug;

    /// The commit staging of this mode: how a commit is classified, admitted,
    /// validated, relocated, published and settled
    /// (`addressing/commit_staging.rs`). A neighbouring protocol the mode
    /// parameterises, called through [`SelectedCommitStaging`];
    /// [`NoCommitStaging<Self>`](NoCommitStaging) where the mode stages
    /// nothing (the object table), `DirectCommitStaging` for offsets
    /// (`addressing/offset.rs`). The `Addressing = Self` bound ties the
    /// staging back to this mode. In MVCC builds it also carries the MVCC
    /// commit hooks (`VisibilityCommitStaging`, which is `MvccCommitStaging`
    /// there and an empty blanket trait otherwise).
    type Commit: CommitStaging<Addressing = Self> + VisibilityCommitStaging;
    /// The recovery staging of this mode: what scan recovery stages from the
    /// recovered region and installs after it (`addressing/recovery_staging.rs`).
    /// A neighbouring protocol the mode parameterises, called through
    /// [`SelectedRecoveryStaging`]; [`NoRecoveryStaging<Self>`](NoRecoveryStaging)
    /// where the mode stages nothing (the object table),
    /// `DirectRecoveryStaging` for offsets (the physical chain index).
    type Recovery: RecoveryStaging<Addressing = Self>;
    /// The durable GC record format of this mode: control-record
    /// identifiers, the control envelope's class count, and how a cycle
    /// certifies a survivor (`addressing/gc_format.rs`). A neighbouring
    /// protocol the mode parameterises, read by the GC through
    /// [`SelectedGcFormat`]. [`ObjectTableGcFormat`] for the object table;
    /// [`SelectedOffsetGcFormat`] for offsets (`OffsetGcFormat`, or
    /// `OffsetMovingGcFormat` with `transaction-gc-offset-moving`).
    type Gc: GcRecordFormat;
    /// The GC moving epoch (`GcRecordFormat::GC_MOVING_EPOCH`): its control
    /// records and the survivor moves a control capture carries.
    /// `!` where the epoch is not compiled in: always for the object table,
    /// and for offsets without `transaction-gc-offset-moving`
    /// (`moving_epoch::SelectedOffsetMovingEpoch`, otherwise
    /// `OffsetMovingEpoch`). Read by the GC control code through
    /// `moving_epoch::SelectedMovingEpoch`.
    type MovingEpoch: super::moving_epoch::GcMovingEpoch;
}

/// The reference side of an addressing mode: what a reference word is, how it
/// is encoded (in a register and in a durable root slot), and how it resolves
/// to an object identity. No hook takes the Store; the Store's extern bridge
/// is [`ExternAddressing`].
///
/// Implemented by [`ObjectTableAddressing`] (this file) and
/// `PersistentOffset` (`addressing/offset.rs`), and called as
/// `SelectedAddressing::hook(..)`: the codec hooks from the libcalls,
/// `store.rs`, `promotion.rs`, `durable_ref.rs`, `mvcc/domains.rs` and
/// recovery's root decoding; the resolution hooks from the
/// `TransactionStateG` helpers (`object_id_for_transaction_ref_handle`,
/// `transaction_ref_handle_for_object_id_avoiding`, the `acquire_tref_*`
/// permission paths) and the libcalls' live-reference decoding. No hook
/// writes durable state; the two that take `&mut` state (`cached_identity`,
/// `persistent_reference_for_object`) may fill the mode's RAM read caches.
/// M04 4.5 ("Reference words").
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
    /// Decode a reference word into its [`RefClass`] without touching a
    /// store. An error is a bit pattern the mode does not use (offsets:
    /// `DirectRef::decode` rejects it). The object table has no persistent
    /// words and no bridge tag: every non-null, non-i31 word is `Volatile`.
    /// Callers branch on the class before resolving: the libcalls' snapshot
    /// values (`transaction_snapshot_value`), promotion of snapshot references
    /// (`promotion.rs`), MVCC snapshot validation (`mvcc/domains.rs`), and
    /// the provided `is_persistent_ref` and `names_no_object`.
    fn classify_ref(raw: Self::Ref) -> Result<RefClass>;
    /// The word names a persistent object. False without decoding for a
    /// mode whose words never name one (`RefWord::NAMES_PERSISTENT`); an
    /// undecodable word is not persistent. Callers use it to skip work a
    /// persistent object never needs: the escape-mark paths
    /// (`transaction_preserve_tref_result_impl`, the offsets'
    /// `preserve_commit_stack_roots`) skip the leased identity lookup. Not
    /// overridden.
    #[inline]
    fn is_persistent_ref(raw: Self::Ref) -> bool {
        <Self::Ref as RefWord>::NAMES_PERSISTENT
            && matches!(Self::classify_ref(raw), Ok(RefClass::Persistent))
    }
    /// The word names no transaction object: null, i31 or an extern bridge.
    /// A mode whose words cannot tell a bridge from an object handle
    /// (`RefWord::TAGS_EXTERN_BRIDGE` false: the object table) cannot rule a
    /// bridge out and reports true for every word, so a check built on it is
    /// vacuous there. Its one caller is the assertion in
    /// `TransactionExternalizedRefHostData::new` (`durable_ref.rs`) that a
    /// word cached without a root cell names no object. Not overridden.
    #[inline]
    fn names_no_object(raw: Self::Ref) -> bool {
        !<Self::Ref as RefWord>::TAGS_EXTERN_BRIDGE
            || matches!(
                Self::classify_ref(raw),
                Ok(RefClass::Null | RefClass::I31(_) | RefClass::Extern(_))
            )
    }
    /// Wrap a volatile object handle (an object-table or transaction-local
    /// handle) as a reference word: the object table's word is the handle
    /// itself; offsets tag it (`DirectRef::Volatile`) and fail for handle 0.
    /// Called by `TransactionStateG::transaction_ref_handle_for_object_id_avoiding`
    /// when an object has no persistent word, by the static allocation
    /// libcalls (`transaction_object_ref_handle_for_shared_object_id`), and
    /// by tests.
    fn encode_volatile(handle: u32) -> Result<Self::Ref>;
    /// Wrap a Store extern bridge handle (allocated by
    /// `StoreOpaque::transaction_extern_handle`, which is its one caller) as a
    /// reference word: the object table's word is the handle itself; offsets
    /// tag it (`DirectRef::Extern`) so `classify_ref` tells it from an object
    /// handle, and fail for handle 0. The object table never fails.
    fn encode_extern(handle: u32) -> Result<Self::Ref>;
    /// The extern bridge handle a reference word carries, if it is one; the
    /// inverse of `encode_extern`. Offsets return `None` for every word that
    /// is not `RefClass::Extern`; the object table cannot tell and returns
    /// every word as a handle, which its caller,
    /// `StoreOpaque::transaction_extern_for_handle`, then looks up in the
    /// Store's bridge map (an unregistered handle finds nothing).
    fn extern_bridge_handle(raw: Self::Ref) -> Option<u32>;
    /// The object id cached for a persistent word, without resolving it:
    /// offsets answer from the mutator's receiver cache when the admitted
    /// segment holds the word's frame, and `Ok(None)` on a miss or for a
    /// non-persistent word. Called first by the `acquire_tref_read`/`write`
    /// permission paths (`state.rs`), which fall back to the full resolution
    /// (`object_id_for_ref`) on `None`. Provided for a mode whose words never
    /// name a persistent object: no word has one; a mode whose words do must
    /// override it (offsets do).
    #[inline(always)]
    fn cached_identity(
        _state: &mut TransactionStateG<Self::Components>,
        _raw: Self::Ref,
    ) -> Result<Option<ObjectId>> {
        const { assert_no_persistent_words::<Self::Ref>() };
        Ok(None)
    }
    /// The physical reference word of a persistent object, when it has one:
    /// offsets return the word of the object's current record (a
    /// transaction-local or never-published object has none, `Ok(None)`),
    /// caching the record's frame for the reads that follow. Called by
    /// `TransactionStateG::transaction_ref_handle_for_object_id_avoiding`
    /// before it falls back to a volatile handle (`encode_volatile`), which is
    /// how an object id becomes a word for a global, table or result.
    /// Provided for a mode whose words never name a persistent object: no
    /// object has one; a mode whose words do must override it (offsets do).
    #[inline(always)]
    fn persistent_reference_for_object(
        _state: &mut TransactionStateG<Self::Components>,
        _objects: &mut ObjectTable,
        _object: ObjectId,
    ) -> Result<Option<Self::Ref>> {
        const { assert_no_persistent_words::<Self::Ref>() };
        Ok(None)
    }
    /// Resolve an object reference word to its identity: the canonical
    /// resolution behind `TransactionStateG::object_id_for_transaction_ref_handle`,
    /// which every builtin and commit path uses. The object table looks the
    /// handle up in the transaction-local table, then the shared object
    /// table; offsets do the same for a volatile word and resolve a
    /// persistent word to the identity its record carries (from the receiver
    /// cache, or under the admitted segment's or a leased source admission).
    /// An error is a word that names no live object (null, i31, a bridge, a
    /// stale or unknown handle); callers that tolerate that use
    /// `known_object_id_for_transaction_ref_handle`, which maps it to `None`.
    fn object_id_for_ref(
        state: &TransactionStateG<Self::Components>,
        objects: &ObjectTable,
        raw: Self::Ref,
    ) -> Result<ObjectId>;
    /// The volatile handle of a word read without an attached transaction
    /// state, which the caller then resolves in the shared object table
    /// alone. Called by the libcalls' live-reference decoding
    /// (`live_ref_value_from_raw`) for a persistent-object slot value when no
    /// state is attached. The object table's word is the handle; offsets
    /// accept only a `RefClass::Volatile` word and fail for any other, since
    /// a persistent word needs the state's source admission to resolve.
    fn detached_volatile_handle(raw: Self::Ref) -> Result<u32>;
    /// Decode one durable root slot (`Addressing::ROOT_SLOT_BYTES` wide).
    /// `Some` names the physical record the slot points at and the object
    /// identity cached beside it; `None` is a slot that references no object
    /// (an error is a malformed slot). Called by recovery when it reads a
    /// durable root publication (`vm/memory/tmemory/recovery.rs`: root
    /// object ids and direct root targets; the non-object metadata
    /// validation). Only offset builds call it. Required even of a mode whose
    /// words never name a persistent object (the object table bails): see
    /// the trait's `# Implementing`.
    fn decode_root_slot(
        slot: &[u8],
    ) -> Result<Option<(super::direct_address::PersistentDirectRef, super::ObjectId)>>;
    /// A live GC or untyped reference word classified without ambiguity;
    /// `None` leaves it to the ordinary live-reference resolution. Called by
    /// the libcalls' `live_ref_value_from_raw` for the GC and untyped
    /// live-reference kinds before that resolution, with `state` absent
    /// when no transaction state is attached. Offsets decode every direct
    /// reference word (`Some`): null, i31, a volatile or persistent object
    /// (a persistent one requires `state`), and fail for a bridge word, which
    /// needs a Store-aware durable binding; an untagged word wider than 32
    /// bits, which is no direct reference (an untyped slot's native function
    /// pointer), gives `None`.
    /// Provided for a mode whose words never name a persistent object, which
    /// leaves every word to that resolution; a mode whose words do must
    /// override it (offsets do).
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
/// Implemented by [`ObjectTableAddressing`] (this file) and
/// `PersistentOffset` (`addressing/offset.rs`, through the Store's
/// `direct_extern_roots.rs`), called as `SelectedAddressing::hook(store, ..)`
/// from the libcalls (snapshot normalization and materialization of
/// transactional globals and tables, exception payloads, extern roots),
/// `vm/libcalls/mvcc_commit.rs`, `store.rs` and `store/gc.rs`. The callers
/// of the two bridge-word hooks reach them only for a `RefClass::Extern`
/// word or an offset-only snapshot (`GlobalSnapshot::RootedExtern`), which
/// object-table builds never produce, so its bailing bodies are not reached
/// there in practice.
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
    /// `wasmtime_environ::TransactionAddressing::exception_payload_converts`
    /// and emits the `transaction_exception_payload_word`/`_ref` libcalls
    /// only when it is true; the assertions after `SelectedAddressing` keep
    /// the mirror equal to this value for both modes.
    const EXCEPTION_PAYLOAD_CONVERTS: bool;

    /// The value of a Store extern bridge word, as a durable
    /// [`ObjectValue::ExternRef`] identity: offsets resolve the bridge to its
    /// native extern and register (or find) the extern's live identity in
    /// the durable reference registry. Called by the libcalls'
    /// `transaction_snapshot_value` for a word that classifies as
    /// `RefClass::Extern`. Fails for a word that is not a registered bridge.
    /// Required even of a mode whose words do not tag bridges (the object
    /// table bails): see the trait's `# Implementing`.
    fn extern_ref_value(store: &mut StoreOpaque, raw: Self::Ref) -> Result<ObjectValue>;
    /// The word that stands for a durable extern identity, when a snapshot
    /// or object value holding `identity` is turned back into a live
    /// transactional reference (the libcalls' MVCC global and table snapshot
    /// materialization, `transaction_snapshot_raw_from_object_value`). The
    /// object table returns the native extern the durable registry binds to
    /// `identity` and fails, naming `context`, when none is registered;
    /// offsets create a Store extern bridge for it
    /// (`StoreOpaque::direct_extern_for_durable_identity`) and ignore
    /// `context`.
    fn extern_raw_for_identity(
        store: &mut StoreOpaque,
        identity: DurableExternIdentity,
        context: &str,
    ) -> Result<Self::Ref>;
    /// Refresh the durable registry's native addresses of the Store's explicit
    /// durable extern bindings, after a native GC may have moved their
    /// referents. Offsets re-read each binding's owned root (and do so at the
    /// start of every bridge hook too); the object table has no owned
    /// bindings and does nothing. Called by the libcalls before a persistent
    /// table snapshot is normalized (`normalize_persistent_table_snapshot`).
    fn refresh_extern_bindings(store: &mut StoreOpaque) -> Result<()>;
    /// Drop Store extern bridge roots that no inventory root reaches. Only
    /// called at a quiescent transaction boundary: by the Store's volatile
    /// collection (`collect_transaction_objects`, `store/gc.rs`) after it
    /// checked that no frame, suspension or borrowed callback buffer is live.
    /// Offsets keep every bridge a stack, global, table, workspace or (MVCC)
    /// retained version still names and drop the rest; explicit durable
    /// bindings are never pruned. The object table does nothing: its bridges
    /// live only within a call's extern scope, and the Store clears them when
    /// the outermost scope exits (`StoreOpaque::transaction_exit_extern_scope`).
    fn prune_extern_roots(store: &mut StoreOpaque) -> Result<()>;
    /// The native 32-bit extern slot a Store extern bridge word names (the
    /// raw `externref` of the Store's bridge map entry). Called by the
    /// libcalls' `rooted_extern_word` (extern roots of global and table
    /// snapshots) and the MVCC commit's extern snapshot capture
    /// (`vm/libcalls/mvcc_commit.rs`). Fails for a word that is not a bridge
    /// registered in this Store. Required even of a mode whose words do not
    /// tag bridges (the object table bails): see the trait's `# Implementing`.
    fn extern_native_raw(store: &mut StoreOpaque, raw: Self::Ref) -> Result<u32>;
    /// Register an explicit durable binding of the native extern
    /// `raw_gc_ref` to `identity` in the durable reference registry, through
    /// `StoreOpaque::transaction_register_durable_extern_ref` (the public
    /// durable-extern constructor in `values.rs`). Offsets also keep an owned
    /// root for the binding for the Store's lifetime, so it survives moving
    /// native collections; the object table registers the address only.
    fn register_durable_extern(
        store: &mut StoreOpaque,
        raw_gc_ref: u32,
        identity: DurableExternIdentity,
    ) -> Result<()>;
    /// The name a native exception payload field stores for `raw` at `throw`:
    /// null, an i31 immediate, a Store extern bridge handle, or the object's
    /// transaction ref handle. Identity for the object table
    /// (`EXCEPTION_PAYLOAD_CONVERTS` false); generated code calls it only
    /// when the fact is true, through the `transaction_exception_payload_word`
    /// libcall. Offsets map a persistent word to the object's transaction ref
    /// handle (memoized in `DirectStateExt`) and pass the other classes
    /// through; the mapping table is on `state/direct_refs.rs`. Fails when a
    /// persistent word's object has no live slot. The escape mark of a
    /// transaction-local object a payload names is taken for every mode by
    /// the `throw_ref` libcall.
    fn exception_payload_word(store: &mut StoreOpaque, raw: Self::Ref) -> Result<u32>;
    /// The current reference word for a payload name at catch, through the
    /// `transaction_exception_payload_ref` libcall (emitted only when
    /// `EXCEPTION_PAYLOAD_CONVERTS` holds); the inverse of
    /// `exception_payload_word`. Identity for the object table. Offsets
    /// return the volatile word for a transaction-local or volatile object and
    /// the newest committed record's word for a persistent one. A name whose
    /// object is gone (an aborted transaction's object, or one collected while
    /// the exception was held across a quiescent boundary) yields a stale
    /// handle that fails on use, as any stale volatile word does.
    fn exception_payload_ref(store: &mut StoreOpaque, word: u32) -> Result<Self::Ref>;
}

/// The per-Store mutator of an addressing mode (`Addressing::Mutator`):
/// its admitted segment and workspace epoch, around safepoints and polls.
///
/// The mutator caches read facts across builtins: an *admitted segment* (a
/// user region permit held across reads, so a warm read skips admission)
/// and the records or receivers read under it, valid for one *workspace
/// epoch* (the transaction's write workspace as of the last bump). This
/// trait decides when that cache is dropped, handed off and re-entered.
/// Implemented by [`ObjectTableAddressing`] (`state/table_mutator.rs`) and
/// `PersistentOffset` (`state/direct_mutator.rs`). Called through the
/// `TransactionStateG` wrappers of `state/mutator.rs` (as `K::Addressing`),
/// whose callers are the host boundary guards (`func.rs`), the
/// `transaction_mutator_poll` libcall, the commit entry
/// (`preserve_transaction_commit_references`) and the transaction state's
/// begin, workspace, runtime and end paths; the read back-off pair is called
/// directly by `take_workspace` and `install_workspace` (`state.rs`). Every
/// hook but that pair takes `&self` and locks the mutator; only the two
/// segment hooks return an error.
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
    /// Enable or disable the mutator for the current Store thread. Either
    /// way the cached facts and any admitted segment are dropped; returns
    /// whether a segment was held. A disabled mutator caches nothing, so
    /// every read takes the full admission path. Enabled only when control
    /// heads into the guest (the Store's call hook for `CallingWasm` and
    /// `ReturningFromHost`, `store.rs`; the host-call guard of `func.rs` on a
    /// successful return); disabled at every exit from Wasm, on unwinding,
    /// and when `transaction_mutator_poll` fails its handoff.
    fn set_mutator_enabled(state: &TransactionStateG<Self::Components>, enabled: bool) -> bool;
    /// Make subsequent builtins skip mutator caching until the next
    /// `reset_mutator_workspace` (enabling does not lift it), dropping the
    /// current cache and segment. Called when a commit begins
    /// (`preserve_transaction_commit_references`, `try_begin_terminal_commit`),
    /// which establishes its own admission and must not borrow the mutator's.
    fn suppress_mutator(state: &TransactionStateG<Self::Components>);
    /// Leave the admitted segment at a safepoint: drop the segment's permit
    /// and the facts read under it, and return whether a segment was held
    /// (the object table then remembers to re-admit). Called by
    /// `transaction_mutator_poll` when `retain_mutator_segment_at_poll`
    /// declined, which calls `resume_mutator_segment` next if this returned
    /// true. Infallible in both modes today; an error makes the poll disable
    /// the mutator and trap.
    fn suspend_mutator_segment(state: &TransactionStateG<Self::Components>) -> Result<bool>;
    /// True when the poll boundary kept an admitted segment in place, so
    /// `transaction_mutator_poll` skips the suspend/resume handoff. The
    /// provided body says false (the object table always hands off); offsets
    /// override it and keep the segment when its collective admission
    /// revalidates in place (no closed, contended or changed admission).
    #[inline(always)]
    fn retain_mutator_segment_at_poll(_state: &TransactionStateG<Self::Components>) -> bool {
        false
    }
    /// Re-enter the segment left at a safepoint, before Wasm resumes: re-admit
    /// a user region permit if the mutator is enabled, not suppressed and a
    /// transaction (not a terminal commit) is active; otherwise leave the
    /// mutator empty. The object table re-admits only if the preceding
    /// `suspend_mutator_segment` dropped a segment. An error (admission refused) makes the poll disable the
    /// mutator and trap. Called only by `transaction_mutator_poll`.
    fn resume_mutator_segment(state: &TransactionStateG<Self::Components>) -> Result<()>;
    /// Drop cached facts and the admitted segment without changing the
    /// workspace epoch, when what they were read from changes: a new region
    /// runtime (`set_shared_region_runtime`), a new durable log
    /// (`install_durable_log`), or the end of the transaction (`clear_active`).
    fn invalidate_mutator(state: &TransactionStateG<Self::Components>);
    /// Start a new workspace epoch: drop the cache, so no fact read under the
    /// old write workspace answers a later read. Called when the transaction
    /// stages an object write (`state.rs`) and when a workspace is taken or
    /// installed (`take_workspace`, `install_workspace`).
    fn bump_mutator_workspace(state: &TransactionStateG<Self::Components>);
    /// Start the workspace of a newly activated transaction
    /// (`activate_transaction`): drop the cache and clear suppression. The
    /// object table restarts its epoch at 0 and clears its read back-off;
    /// offsets advance the epoch, as `bump_mutator_workspace` does.
    fn reset_mutator_workspace(state: &TransactionStateG<Self::Components>);
    /// Take the read back-off flag (`Visibility::ReadBackoff`) out of the
    /// mutator when a workspace is suspended (`take_workspace` stores it in
    /// the `TransactionWorkspace`), leaving the default (not backed off). The
    /// object table keeps the flag, set when a read witness fails; the
    /// provided body returns the default for a mode with no back-off
    /// (offsets).
    #[inline(always)]
    fn take_read_backoff(
        _state: &mut TransactionStateG<Self::Components>,
    ) -> ReadBackoffOf<Self::Components> {
        Default::default()
    }
    /// Restore the read back-off flag saved by `take_read_backoff` when a
    /// workspace is installed (`install_workspace`). The object table writes
    /// it back into its mutator; the provided body drops it (offsets).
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
/// Called as `SelectedAddressing::hook(state, objects, ..)` by the
/// transactional struct and array builtins of `vm/libcalls.rs`
/// (`transaction_tstruct_get`/`set`, `transaction_tarray_get`/`set`/`len`/
/// `fill`/`copy`/`init_data`/`init_elem`), after they flushed pending
/// tmemory stores and checked the transaction is active; and
/// `read_cached_object` by `TransactionStateG::read_object_request`, the
/// shared object read path, inside its source priority (staged, then
/// transaction-local, then the mode's cache, then the canonical read with
/// its permission and snapshot checks).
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
    /// the transaction's write workspace. Called by the set, fill and init
    /// builtins before they resolve `raw` and stage the write, and by the
    /// offsets' `copy_array_range` for its destination. Offsets resolve a
    /// persistent word against its version chain and record the visible
    /// source; the object table does nothing (writes are staged by identity).
    fn prepare_write_source(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        raw: Self::Ref,
    ) -> Result<()>;
    /// Read a struct field or array element (`ObjectRead::StructField`,
    /// `ObjectRead::ArrayElement`) through `raw`, for the
    /// `transaction_tstruct_get` and `transaction_tarray_get` builtins.
    /// [`ObjectFieldRead::Abi`] is a fast-path answer the builtin returns as
    /// is; [`ObjectFieldRead::Value`] the builtin converts to its return ABI.
    /// Offsets try the direct read of the word's visible record and fall
    /// back to `read_object_request` by identity; the object table resolves
    /// the identity and reads through its record cache
    /// (`read_object_scalar_abi_or_value`). Errors are those of resolution
    /// and of the read (out of bounds, wrong kind, a read conflict).
    fn read_field(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        raw: Self::Ref,
        read: ObjectRead,
    ) -> Result<ObjectFieldRead>;
    /// The length of the array `raw` names, for the `transaction_tarray_len`
    /// builtin. Offsets try the direct read of the word's record first; both
    /// modes otherwise resolve the identity and call
    /// `TransactionStateG::read_array_len`, which takes the ordinary read
    /// path (and its read permission).
    fn read_array_len(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        raw: Self::Ref,
    ) -> Result<usize>;
    /// Copy `len` elements of the array `src` names from `src_index` into the
    /// array `dst` (resolved to `dst_object`) at `dst_index`, for the
    /// `transaction_tarray_copy` builtin, which rejects null words and
    /// resolves `dst_object` first. Offsets read the source payload through
    /// its word, check the range, prepare `dst`'s write source and stage the
    /// copied elements; the object table resolves `src` and copies by
    /// identity (`TransactionStateG::copy_array_range`). Fails on an out of
    /// bounds or overflowing range or a source that is not an array.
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
    /// transaction-local priority; `None` takes the canonical read. Called by
    /// `TransactionStateG::read_object_request`. The object table answers
    /// from its mutator's bounded record cache when the mutator is eligible,
    /// the read permission is held and the read witness still validates (a
    /// failed witness backs the mutator off and returns `None`); offsets
    /// cache in their direct reads instead and always return `None`. A
    /// `Some` must equal what the canonical read would return.
    fn read_cached_object(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        object: ObjectId,
        request: ObjectRead,
    ) -> Result<Option<ObjectReadResult>>;
    /// The version of the durable object `object` visible to the active
    /// transaction's snapshot, where the mode keeps durable versions outside
    /// the visibility layer; `None` takes the visibility layer's read.
    /// Called by `TransactionStateG::read_object_request`'s canonical path
    /// after the read permission and validation of a persistent object.
    /// Offsets under MVCC: a durable commit's object versions live only in
    /// the physical chain (`stage_native_commit_history` keeps no RAM
    /// history of them), and the object's current record is the newest
    /// installed member, which a commit installs before its timestamp is
    /// published and later commits keep replacing; so the read selects
    /// along the chain like a direct read of the object's word
    /// (2026-11-28, matrix finding F3). Single-version offsets, the in-place
    /// schemes (Undo/Redo: the home version store answers through the
    /// visibility layer) and the object table: always `None` (the current
    /// record is the version the concurrency policy admits; the MVCC domains
    /// hold the table's history).
    fn read_durable_object(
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
/// in-place object homes, `LoggingScheme::IN_PLACE_OBJECTS`): what names a
/// home in the version store, whether a commit overwrites a home or
/// publishes a new version, and the mode's part of a home write. Zero
/// logging produces no home update: the single-version commit may evaluate
/// `writes_home_in_place` there, but with no home list its answer is unused,
/// and the other two hooks are never called.
///
/// Implemented by [`ObjectTableAddressing`] (`Key = ObjectId`, this file)
/// and `PersistentOffset` (`Key = DirectHomeKey`, design D1,
/// `addressing/offset.rs`); the selected mode's key is [`SelectedHomeKey`].
/// Called as `<SelectedAddressing as HomeAddressing>::hook` by the commit
/// paths that build home updates (`commit_object_payloads_with`, `state.rs`;
/// the MVCC `state/mvcc_commit.rs`), by the commit sequences that finalize
/// them (`vm/libcalls/single_version_commit.rs`,
/// `vm/libcalls/mvcc_commit/mvcc_commit_sequence.rs`) and by the durable
/// log's home write (`overwrite_object_home_in_region`, `persist.rs`).
/// M04 4.5 ("In-place homes on offsets"), M06.
///
/// # Implementing
///
/// Every mode implements it: name the version store's `Key` (a `HomeKey`)
/// and state `writes_home_in_place`; override `validate_home_frame` and
/// `finalize_home_updates` if the mode checks or rewrites a home frame
/// (offsets do). Required by `CompleteAddressing`. Checklist: component
/// manual M04 4.10 steps 1 and 2.
pub(crate) trait HomeAddressing: Addressing {
    /// What names an in-place home in the version store (M06 6.2), bound by
    /// `HomeKey`: the object identity `ObjectId` (object table) or the home
    /// record's location, `DirectHomeKey` (offsets). The version store is
    /// keyed by [`SelectedHomeKey`].
    type Key: super::home_versions::HomeKey;

    /// Whether the committed write of a persistent, already published object
    /// overwrites its home in place (`true`) or publishes a new version out of
    /// place. `commit_promotes` is whether the same commit promotes objects
    /// to persistent storage. Asked per written object while the commit
    /// builds its publications and home updates (single-version
    /// `commit_object_payloads_with`, MVCC `state/mvcc_commit.rs`). The
    /// object table answers `!commit_promotes` (a home after-image cannot
    /// name an object with no persistent identity yet); offsets always
    /// answer true (design D1: an existing object is never published out of
    /// place, so its chain stays a single record).
    fn writes_home_in_place(commit_promotes: bool) -> bool;
    /// The mode's own check of an in-place overwrite of the home record at
    /// `header_offset`, beyond the shared identity, length and object-header
    /// checks; `read(offset, len)` reads the region. Runs before the write,
    /// in `overwrite_object_home_in_region` (`persist.rs`), the Undo and Redo
    /// home write; an error aborts the write before any byte changes. The
    /// provided body accepts every frame (the object table); offsets
    /// override it (`validate_direct_home_frame`: a singleton chain with no
    /// predecessor and a null forward cell).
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
    /// it. The object table stores identities and has nothing to do (the
    /// provided body). Called once per commit with home updates, after the
    /// publications are durable and before any home image is logged: by the
    /// single-version commit (`vm/libcalls/single_version_commit.rs`) and the
    /// MVCC commit sequence (`finalize_mvcc_home_images`), where it replaces
    /// a pending entry's draft before any reader sees it. An error fails the
    /// commit before its commit point.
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

/// The checklist's only impl, in every build: any type that implements
/// `Addressing` and every hook sub-trait is a `CompleteAddressing`. It adds
/// no code; a type missing a sub-trait fails the `assert_complete_addressing`
/// or `assert_selected_addressing` const check with the trait's
/// `on_unimplemented` message. Covers `ObjectTableAddressing` and, in offset
/// builds, `PersistentOffset`.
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

/// Object-table addressing: a reference word is a 32-bit handle ([`TableRef`])
/// that resolves to a stable `ObjectId` through the transaction-local and
/// shared object tables; the identity's slot then names the current record.
/// Implements [`Addressing`], [`ReferenceAddressing`], [`ExternAddressing`],
/// [`MutatorAddressing`], [`HomeAddressing`] (`Key = ObjectId`),
/// `MvccExternAddressing` in MVCC builds, and [`ObjectAccessAddressing`]
/// where it is selected (`state/table_mutator.rs`).
///
/// **Selected by:** the default: [`SelectedAddressing`] when
/// `transaction-address-offset` is off (`TransactionAddressingMode::ObjectTable`).
/// Compiled into every build, so its facts and GC format are known to offset
/// builds too.
///
/// **Compared with siblings:** `PersistentOffset` puts a record's physical
/// location in the word and reads the record without a table lookup, but
/// must rewrite words when records move (its commit relocates local handles;
/// its moving epoch rewrites every word). The object table pays a handle
/// lookup per resolution and in return never rewrites a word: a committed
/// version or a GC copy only updates the table, so it stages nothing at
/// commit or recovery (`NoCommitStaging<Self>`, `NoRecoveryStaging<Self>`),
/// its GC copies survivors under certificates ([`ObjectTableGcFormat`]),
/// and it has no moving epoch (`!`). MVCC history stays in RAM
/// (`OUT_OF_PLACE_HISTORY_IN_RECORDS` false); a durable root slot is an
/// 8-byte identity (`ROOT_SLOT_BYTES`); exception payload words need no
/// conversion.
///
/// **State:** stateless marker. Per-Store state is `TableMutatorState` (the
/// admitted segment, a 32-entry record cache, the read back-off) behind
/// `TransactionStateG::mutator`; `StateExt` is `()`.
///
/// **Hot path:** on the default build (Zero logging, object table). A
/// resolution (`object_id_for_ref`) is two `BTreeMap` lookups (the
/// transaction-local handle map, then the shared table's) and a slot index.
/// A field read then checks staged and transaction-local objects and scans
/// the mutator's record cache (at most 32 entries, reached through `&mut`
/// state, so no mutex lock), validating the segment's admission and, under
/// single-version visibility, the read witness around the cached record
/// read; a miss selects the visible record and fills an entry, and the
/// canonical read runs only when the cache path declines. The commit and
/// recovery staging hooks are inlined no-ops: no commit admission, no chain
/// plan, no relocation. The `&self` mutator hooks lock the mutator's mutex.
///
/// Manual: M04 4.5 (Addressing component, "Object table (default)").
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
    /// Returns every word as a handle: a `TableRef` cannot tell a bridge from
    /// an object handle, so the caller's bridge-map lookup decides.
    #[inline(always)]
    fn extern_bridge_handle(raw: TableRef) -> Option<u32> {
        Some(raw.bits())
    }
    /// Every non-null word is a handle: the transaction-local handle map
    /// first, then the shared object table's, each a `BTreeMap` lookup plus
    /// a live-slot check (`object_id_for_volatile_handle`).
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
    /// Always fails: an object-table root slot is an 8-byte identity, not a
    /// physical word. Only offset builds call this hook.
    fn decode_root_slot(
        _slot: &[u8],
    ) -> Result<Option<(super::direct_address::PersistentDirectRef, super::ObjectId)>> {
        bail!("object-table addressing has no direct root slots")
    }
}

impl ExternAddressing for ObjectTableAddressing {
    const EXCEPTION_PAYLOAD_CONVERTS: bool = false;

    /// Always fails: no `TableRef` classifies as `RefClass::Extern`, so the
    /// callers never reach it in an object-table build.
    fn extern_ref_value(_store: &mut StoreOpaque, _raw: TableRef) -> Result<ObjectValue> {
        bail!("object-table references have no extern bridge words")
    }
    /// The native extern the durable reference registry binds to
    /// `identity`, as the word itself; fails, naming `context`, when none is
    /// registered. Creates no bridge.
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
    /// No-op: the object table keeps no owned extern bindings.
    #[inline(always)]
    fn refresh_extern_bindings(_store: &mut StoreOpaque) -> Result<()> {
        Ok(())
    }
    /// No-op: bridges live only within a call's extern scope, which the Store
    /// clears when the outermost scope exits.
    #[inline(always)]
    fn prune_extern_roots(_store: &mut StoreOpaque) -> Result<()> {
        Ok(())
    }
    /// Always fails, like `extern_ref_value`: no `TableRef` is a bridge word.
    fn extern_native_raw(_store: &mut StoreOpaque, _raw: TableRef) -> Result<u32> {
        bail!("object-table references have no extern bridge words")
    }
    /// Registers the address in the durable reference registry only; unlike
    /// offsets, it keeps no owned root for the binding.
    #[inline]
    fn register_durable_extern(
        store: &mut StoreOpaque,
        raw_gc_ref: u32,
        identity: DurableExternIdentity,
    ) -> Result<()> {
        let (durable_refs, _, _) = store.transaction_durable_refs_state_and_object_table_mut();
        durable_refs.register_extern_ref(raw_gc_ref, identity)
    }
    /// Identity: the word already is the payload name
    /// (`EXCEPTION_PAYLOAD_CONVERTS` false, so codegen never calls it).
    #[inline(always)]
    fn exception_payload_word(_store: &mut StoreOpaque, raw: TableRef) -> Result<u32> {
        Ok(raw.bits())
    }
    /// Identity, the inverse of `exception_payload_word`.
    #[inline(always)]
    fn exception_payload_ref(_store: &mut StoreOpaque, word: u32) -> Result<TableRef> {
        Ok(TableRef(word))
    }
}

impl MutatorAddressing for ObjectTableAddressing {
    /// Delegates, like every hook of this impl, to a `table_*` method of
    /// `state/table_mutator.rs`. The `&self` hooks lock
    /// `TransactionStateG::mutator`; the back-off pair takes `&mut` state and
    /// uses `Mutex::get_mut` instead.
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
    /// Overrides the provided default: moves the mutator's read back-off flag
    /// (set when a read witness fails) out with the suspended workspace.
    #[inline]
    fn take_read_backoff(
        state: &mut TransactionStateG<Self::Components>,
    ) -> ReadBackoffOf<Self::Components> {
        state.table_take_read_backoff()
    }
    /// Overrides the provided default: writes the saved flag back into the
    /// mutator when the workspace is installed.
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
// a feature of its own declares its module in its arm. Each arm pins the
// selected type's `KIND` to the mode its feature names, so `KIND` (and
// `TransactionBuildComponents::compiled().addressing`, which reports it)
// agrees with the cargo feature. A third mode adds an arm with its pin (and a
// first arm rejecting two modes, beside the `build.rs` check: component
// manual M04 4.10, steps 3 and 6).
cfg_select! {
    feature = "transaction-address-offset" => {
        mod offset;
        pub(crate) use offset::PersistentOffset;
        /// The addressing mode selected for this build: `PersistentOffset`,
        /// because `transaction-address-offset` is on. The other arm (the
        /// default) selects `ObjectTableAddressing`.
        pub(crate) type SelectedAddressing = PersistentOffset;
        const _: () = assert!(matches!(
            <SelectedAddressing as Addressing>::KIND,
            TransactionAddressingMode::PersistentOffset
        ));
    }
    _ => {
        /// The addressing mode selected for this build: the default,
        /// `ObjectTableAddressing` (`transaction-address-offset` is off). The
        /// other arm selects `PersistentOffset`.
        pub(crate) type SelectedAddressing = ObjectTableAddressing;
        const _: () = assert!(matches!(
            <SelectedAddressing as Addressing>::KIND,
            TransactionAddressingMode::ObjectTable
        ));
    }
}

// The selected mode is complete and has the object reads and writes.
const _: () = assert_selected_addressing::<SelectedAddressing>();

/// The reference word of the selected mode (`Addressing::Ref` of
/// [`SelectedAddressing`]): [`TableRef`] by default, `OffsetRef` with
/// `transaction-address-offset`. Shared code wraps a raw ABI word with
/// `SelectedRef::from_bits` before a hook call.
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

/// The key the selected mode files in-place homes under in the home version
/// store (`HomeAddressing::Key`): `ObjectId` by default, `DirectHomeKey`
/// (the home record's location) with `transaction-address-offset`.
pub(crate) type SelectedHomeKey = <SelectedAddressing as HomeAddressing>::Key;

/// The commit staging of the selected mode (`Addressing::Commit`):
/// `NoCommitStaging<ObjectTableAddressing>` by default,
/// `DirectCommitStaging` with `transaction-address-offset`. The commit
/// pipeline calls every `CommitStaging` hook through this name.
pub(crate) type SelectedCommitStaging = <SelectedAddressing as Addressing>::Commit;

/// The recovery staging of the selected mode (`Addressing::Recovery`):
/// `NoRecoveryStaging<ObjectTableAddressing>` by default,
/// `DirectRecoveryStaging` with `transaction-address-offset`. Called by the
/// Store's open of recovered persistent storage.
pub(crate) type SelectedRecoveryStaging = <SelectedAddressing as Addressing>::Recovery;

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
