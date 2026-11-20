//! Persistent addressing modes. A mode names what a persistent reference word
//! denotes and how a read resolves it.
//!
//! [`Addressing`] holds a mode's facts and associated types. Its hooks are
//! grouped by concern into sub-traits, each implemented by every mode:
//!
//! | Trait | Hooks |
//! |---|---|
//! | [`CommitAddressing`] | classify, admit and validate a commit; relocate at the commit point; publish; settle the outcome |
//! | [`ReferenceAddressing`] | decode and encode reference words; resolve identities; the Store's extern bridge |
//! | [`MutatorAddressing`] | the per-Store mutator's segment and workspace epoch |
//! | [`RecoveryAddressing`] | durable root slots; staged install from a recovered region |
//! | [`HomeAddressing`] | in-place object homes: which committed writes overwrite a home, and the mode's own check of a home overwrite |
//! | `MvccAddressing` (`addressing/mvcc.rs`, MVCC builds) | the native graph and committed targets of an MVCC commit, explicit durable extern bindings |
//!
//! `SelectedAddressing` picks the build's mode; dispatch is static.

use super::persist::{DurableSink, PendingCommitLogEntry, PendingPublication, StreamPublisher};
use super::region_runtime::{PersistentGcRegionPermit, TransactionRegionRuntime};
use super::state::{PersistentRootDelta, TransactionStateG};
use super::{ObjectId, ObjectTable, TransactionAddressingMode, TransactionBuildComponents};
use super::{ObjectValue, durable_ref::DurableExternIdentity};
use crate::prelude::*;
use crate::runtime::store::StoreOpaque;
use crate::runtime::vm::RecoveredRegion;
use wasmtime_environ::TransactionRefBits;

#[cfg(feature = "transaction-mvcc")]
mod mvcc;
#[cfg(feature = "transaction-mvcc")]
pub(crate) use mvcc::MvccAddressing;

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
pub(crate) trait Addressing: 'static + Sized + Send + Sync {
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
    /// Durable seal-record magic (gc_control).
    const GC_SELECTION_MAGIC: &'static [u8; 8];
    /// Durable carrier-record magic (gc_control).
    const GC_CERTIFICATE_MAGIC: &'static [u8; 8];
    /// Durable control-closure digest domain (gc_control).
    const GC_CLOSURE_TAG: &'static [u8];
    /// Number of durable control classes (gc_control).
    const CONTROL_CLASS_COUNT: usize;
    /// The control seal can certify a survivor where it lies: an in-place
    /// witness (GCIP1) that names the survivor's current record, written by
    /// no copy and committed only by the selected seal. Retirement keeps every
    /// chunk a selected carrier names. Sound because a capture certifies only
    /// immutable records (`LoggingScheme::CERTIFIED_COPY_ALLOWED`). Object
    /// table and offsets both can. Compatibility rule 5 reads it: a scheme
    /// whose control capture cannot be skipped needs it for a
    /// `TransactionGcReclamation::NonMoving` cycle.
    const GC_WITNESSES_SURVIVORS: bool;
    /// A compacting cycle copies survivors (the mixed-chunk cleaner, and the
    /// control capture for each survivor still at its ordinary publication,
    /// batching small ones), and a committed physical copy (GCRL2) is a proof
    /// kind of this mode (object table). Offsets never copy outside the moving
    /// epoch: every survivor is witnessed. `survivor_proof` combines the two
    /// facts with the cycle's reclamation.
    const GC_COPIES_SURVIVORS: bool;
    /// The control seal also carries each survivor's physical version-chain
    /// members (offsets: references name records, so older members stay
    /// addressable). The object table resolves identities and has no chains.
    const GC_CHAIN_MEMBERS: bool;
    /// A completed cycle of a collector with offset relocation
    /// (`PersistentCollector::OFFSET_RELOCATION`) ends with an exclusive
    /// epoch that copies the whole live graph and rewrites its physical
    /// references (offsets with `transaction-gc-offset-moving`). Its control
    /// authority is bootstrapped for that epoch before marking, so a cycle
    /// cannot skip it (compatibility rule 5). The object table relocates
    /// through its identities instead and has no such epoch.
    const GC_MOVING_EPOCH: bool;
    /// Width of one root slot in a durable root publication payload.
    const ROOT_SLOT_BYTES: usize;
    /// A reference word is converted when it enters or leaves a native
    /// exception payload (see `ReferenceAddressing::exception_payload_word`).
    /// A payload field holds the 32-bit object-table name of the reference,
    /// which no commit, promotion or relocation rewrites, so the commit's root
    /// inventory never needs to see inside an exception object. The object
    /// table's word is that name (false); an offset word is a physical alias
    /// (true). Codegen reads the mirror
    /// `wasmtime_environ::TransactionAddressing::exception_payload_converts`.
    const EXCEPTION_PAYLOAD_CONVERTS: bool;

    /// Machine word of a transactional reference in Wasm and libcalls.
    type RefBits: Copy + Eq + core::fmt::Debug + Into<u64>;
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
    /// Recovery work staged inside scan recovery, before the Store takes its
    /// runtime locks (the physical chain rebuild in offset addressing).
    type RecoveredInstall: Send;
    /// What names an in-place home in the version store: the object identity
    /// (object table) or the home record's location (offsets).
    type HomeKey: super::home_versions::HomeKey;
}

/// The commit side of an addressing mode: classify, admit and validate a
/// commit, relocate the references its commit point rewrites, publish its
/// records, and settle the outcome.
pub(crate) trait CommitAddressing: Addressing {
    /// Classify the commit before any effect; must not mutate durable state.
    fn prepare_commit(
        state: &mut TransactionStateG<Self>,
        objects: &ObjectTable,
    ) -> Result<Self::PreparedCommit>;
    /// Freeze Store attachment until the commit's root fixups finish.
    fn acquire_commit_admission(
        prepared: &Self::PreparedCommit,
        state: &TransactionStateG<Self>,
        runtime: &TransactionRegionRuntime,
    ) -> Result<Option<Self::CommitAdmission>>;
    /// Prove the plan still matches the transaction before publication.
    fn validate_pending_commit(
        prepared: &Self::PreparedCommit,
        state: &TransactionStateG<Self>,
        objects: &ObjectTable,
    ) -> Result<()>;
    /// Prove the plan still matches the prepared publications.
    fn validate_commit(
        prepared: &Self::PreparedCommit,
        state: &TransactionStateG<Self>,
        publications: &[PendingPublication],
        roots: &PersistentRootDelta,
    ) -> Result<()>;
    /// Keep the admission after an uncertain commit point.
    fn retain_quarantined_admission(
        state: &mut TransactionStateG<Self>,
        admission: Option<Self::CommitAdmission>,
    );
    /// Targets the commit point must relocate references to, when it has any.
    fn relocation_targets(
        prepared: &Self::PreparedCommit,
        state: &TransactionStateG<Self>,
        publications: &[PendingPublication],
        markers: &[PendingCommitLogEntry],
    ) -> Result<Option<Self::Targets>>;
    /// Run `publish` with every reference rewritten to `targets` admitted.
    fn publish_relocated<R>(
        store: &mut StoreOpaque,
        targets: &Self::Targets,
        publish: impl FnOnce(&mut TransactionStateG<Self>, &mut ObjectTable) -> Result<R>,
    ) -> Result<R>;
    /// Plan the durable chain of a publication batch, if the mode has one.
    fn prepare_publication_plan(
        state: &mut TransactionStateG<Self>,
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
        state: &mut TransactionStateG<Self>,
        publications: &[PendingPublication],
        result: &Result<Vec<PendingCommitLogEntry>>,
    ) -> Result<()>;
    /// Take ownership of the decision once the commit point is durable.
    fn after_commit_lp(state: &mut TransactionStateG<Self>) -> Result<()>;
    /// Retire the publication outcome after the transaction ended.
    fn finish_outcome(state: &mut TransactionStateG<Self>) -> Result<()>;
    /// Retire the publication outcome of an aborted transaction.
    fn abort_outcome(state: &mut TransactionStateG<Self>) -> Result<()>;
    /// Retain escaping volatile objects as roots before commit promotion.
    fn preserve_commit_stack_roots(store: &mut StoreOpaque) -> Result<()>;
}

/// The reference side of an addressing mode: what a reference word is, how it
/// resolves to an object identity, and the Store's extern bridge words.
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
        state: &mut TransactionStateG<Self>,
        raw: TransactionRefBits,
    ) -> Result<Option<ObjectId>>;
    /// The physical reference word of a persistent object, when it has one.
    fn persistent_reference_for_object(
        state: &mut TransactionStateG<Self>,
        objects: &mut ObjectTable,
        object: ObjectId,
    ) -> Result<Option<TransactionRefBits>>;
    /// Resolve an object reference word to its identity.
    fn object_id_for_ref(
        state: &TransactionStateG<Self>,
        objects: &ObjectTable,
        raw: TransactionRefBits,
    ) -> Result<ObjectId>;
    /// The volatile handle of a word read without an attached transaction state.
    fn detached_volatile_handle(raw: TransactionRefBits) -> Result<u32>;
    /// A live GC or untyped reference word classified without ambiguity;
    /// `None` leaves it to the ordinary live-reference resolution.
    fn live_ref_value(
        state: Option<&TransactionStateG<Self>>,
        objects: &mut ObjectTable,
        raw: u64,
    ) -> Result<Option<ObjectValue>>;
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
    fn set_mutator_enabled(state: &TransactionStateG<Self>, enabled: bool) -> bool;
    /// Make subsequent builtins skip mutator caching.
    fn suppress_mutator(state: &TransactionStateG<Self>);
    /// Leave the admitted segment at a safepoint.
    fn suspend_mutator_segment(state: &TransactionStateG<Self>) -> Result<bool>;
    /// True when the poll boundary kept an admitted segment in place.
    #[inline(always)]
    fn retain_mutator_segment_at_poll(_state: &TransactionStateG<Self>) -> bool {
        false
    }
    /// Re-enter the segment left at a safepoint.
    fn resume_mutator_segment(state: &TransactionStateG<Self>) -> Result<()>;
    /// Drop cached facts without changing the workspace epoch.
    fn invalidate_mutator(state: &TransactionStateG<Self>);
    /// Start a new workspace epoch.
    fn bump_mutator_workspace(state: &TransactionStateG<Self>);
    /// Reset the workspace epoch and suppression.
    fn reset_mutator_workspace(state: &TransactionStateG<Self>);
    /// Take the read back-off flag when a workspace is suspended.
    #[inline(always)]
    fn take_read_backoff(_state: &mut TransactionStateG<Self>) -> bool {
        false
    }
    /// Restore the read back-off flag when a workspace is installed.
    #[inline(always)]
    fn restore_read_backoff(_state: &mut TransactionStateG<Self>, _backoff: bool) {}
    #[cfg(test)]
    fn mutator_segment_active_for_test(state: &TransactionStateG<Self>) -> bool;
    #[cfg(test)]
    fn mutator_handoffs_for_test(state: &TransactionStateG<Self>) -> u64;
}

/// The recovery side of an addressing mode: durable root slots and the
/// mode's staged install from a recovered region.
pub(crate) trait RecoveryAddressing: Addressing {
    /// Decode one durable root slot. `Some` names the physical record the slot
    /// points at and the object identity cached beside it; `None` is a slot
    /// that references no object.
    fn decode_root_slot(
        slot: &[u8],
    ) -> Result<Option<(super::direct_address::PersistentDirectRef, super::ObjectId)>>;

    /// Stage mode-specific recovery from the recovered region, inside the
    /// scan-recovery callback.
    fn prepare_recovered_install(
        state: &TransactionStateG<Self>,
        recovered: &RecoveredRegion,
    ) -> Result<Self::RecoveredInstall>;
    /// Apply staged recovery after leaving the scan callbacks and every mapped
    /// read borrow, before live metadata is installed.
    fn install_recovered_staging(
        install: Self::RecoveredInstall,
        runtime: &TransactionRegionRuntime,
        staged: &TransactionRegionRuntime,
        permit: &PersistentGcRegionPermit,
    ) -> Result<()>;

    /// Mode-specific framing of a record an in-place survivor witness
    /// (GCIP1) names, beyond the shared witness rules (original ordinary
    /// source, no predecessor, unchanged record). The object table accepts
    /// any validated record; offsets need a direct reference in one region.
    fn validate_survivor_witness(record: &super::persist::GcObjectRecordRef) -> Result<()> {
        let _ = record;
        Ok(())
    }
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

/// The proof a cycle of `reclamation` gives a survivor, from the facts of
/// addressing `A`. A mode that cannot copy always witnesses. A mode with both
/// proofs copies only when the cycle may move survivors.
pub(crate) const fn survivor_proof<A: Addressing>(
    reclamation: super::TransactionGcReclamation,
) -> SurvivorProof {
    if A::GC_WITNESSES_SURVIVORS && (!A::GC_COPIES_SURVIVORS || !reclamation.moves_survivors()) {
        SurvivorProof::Witness
    } else {
        SurvivorProof::Copy
    }
}

/// The in-place home side of an addressing mode (logging schemes with
/// in-place object homes, `LoggingScheme::IN_PLACE_OBJECTS`). Zero logging
/// never reaches these hooks with a home.
pub(crate) trait HomeAddressing: Addressing {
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
        _state: &mut TransactionStateG<Self>,
        _objects: &mut ObjectTable,
        _publications: &[PendingPublication],
        _markers: &[PendingCommitLogEntry],
        _homes: &mut [super::object_table::ObjectHomeUpdate],
    ) -> Result<()> {
        Ok(())
    }
}

/// Object-table addressing: stable object identities resolved through the
/// object table.
#[derive(Debug)]
pub(crate) struct ObjectTableAddressing;

impl Addressing for ObjectTableAddressing {
    const KIND: TransactionAddressingMode = TransactionAddressingMode::ObjectTable;
    const RELOCATION: bool = true;
    const MUTABLE_HOMES: bool = true;
    const OUT_OF_PLACE_HISTORY_IN_RECORDS: bool = false;
    const GC_SELECTION_MAGIC: &'static [u8; 8] = b"GCSL0004";
    const GC_CERTIFICATE_MAGIC: &'static [u8; 8] = b"GCCR0004";
    const GC_CLOSURE_TAG: &'static [u8] = b"wasmtime-transaction-control-closure-v4\0";
    const CONTROL_CLASS_COUNT: usize = 7;
    const GC_WITNESSES_SURVIVORS: bool = true;
    const GC_COPIES_SURVIVORS: bool = true;
    const GC_CHAIN_MEMBERS: bool = false;
    const GC_MOVING_EPOCH: bool = false;
    const ROOT_SLOT_BYTES: usize = 8;
    const EXCEPTION_PAYLOAD_CONVERTS: bool = false;

    type RefBits = wasmtime_environ::TransactionRefBits;
    type Mutator = super::state::TableMutatorState;
    type StateExt = ();

    type PreparedCommit = ();
    type CommitAdmission = ();
    type Targets = ();
    type PublicationPlan = ();
    type RecoveredInstall = ();
    type HomeKey = ObjectId;
}

impl HomeAddressing for ObjectTableAddressing {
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
    fn prepare_commit(_state: &mut TransactionStateG<Self>, _objects: &ObjectTable) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn acquire_commit_admission(
        _prepared: &(),
        _state: &TransactionStateG<Self>,
        _runtime: &TransactionRegionRuntime,
    ) -> Result<Option<()>> {
        Ok(None)
    }
    #[inline(always)]
    fn validate_pending_commit(
        _prepared: &(),
        _state: &TransactionStateG<Self>,
        _objects: &ObjectTable,
    ) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn validate_commit(
        _prepared: &(),
        _state: &TransactionStateG<Self>,
        _publications: &[PendingPublication],
        _roots: &PersistentRootDelta,
    ) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn retain_quarantined_admission(_state: &mut TransactionStateG<Self>, _admission: Option<()>) {}
    #[inline(always)]
    fn relocation_targets(
        _prepared: &(),
        _state: &TransactionStateG<Self>,
        _publications: &[PendingPublication],
        _markers: &[PendingCommitLogEntry],
    ) -> Result<Option<()>> {
        Ok(None)
    }
    #[inline]
    fn publish_relocated<R>(
        store: &mut StoreOpaque,
        _targets: &(),
        publish: impl FnOnce(&mut TransactionStateG<Self>, &mut ObjectTable) -> Result<R>,
    ) -> Result<R> {
        let (state, objects) = store
            .transaction_state_for_mode_and_object_table_mut::<Self>()
            .context("object-table addressing is not this build's addressing mode")?;
        publish(state, objects)
    }
    #[inline(always)]
    fn prepare_publication_plan(
        _state: &mut TransactionStateG<Self>,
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
        _state: &mut TransactionStateG<Self>,
        _publications: &[PendingPublication],
        _result: &Result<Vec<PendingCommitLogEntry>>,
    ) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn after_commit_lp(_state: &mut TransactionStateG<Self>) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn finish_outcome(_state: &mut TransactionStateG<Self>) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn abort_outcome(_state: &mut TransactionStateG<Self>) -> Result<()> {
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
        _state: &mut TransactionStateG<Self>,
        _raw: TransactionRefBits,
    ) -> Result<Option<ObjectId>> {
        Ok(None)
    }
    #[inline(always)]
    fn persistent_reference_for_object(
        _state: &mut TransactionStateG<Self>,
        _objects: &mut ObjectTable,
        _object: ObjectId,
    ) -> Result<Option<TransactionRefBits>> {
        Ok(None)
    }
    #[inline]
    fn object_id_for_ref(
        state: &TransactionStateG<Self>,
        objects: &ObjectTable,
        raw: TransactionRefBits,
    ) -> Result<ObjectId> {
        state.object_id_for_volatile_handle(objects, u32::try_from(raw)?)
    }
    #[inline(always)]
    fn detached_volatile_handle(raw: TransactionRefBits) -> Result<u32> {
        Ok(u32::try_from(raw)?)
    }
    #[inline(always)]
    fn live_ref_value(
        _state: Option<&TransactionStateG<Self>>,
        _objects: &mut ObjectTable,
        _raw: u64,
    ) -> Result<Option<ObjectValue>> {
        Ok(None)
    }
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
    fn set_mutator_enabled(state: &TransactionStateG<Self>, enabled: bool) -> bool {
        state.table_set_mutator_enabled(enabled)
    }
    #[inline]
    fn suppress_mutator(state: &TransactionStateG<Self>) {
        state.table_suppress_mutator()
    }
    #[inline]
    fn suspend_mutator_segment(state: &TransactionStateG<Self>) -> Result<bool> {
        state.table_suspend_mutator_segment()
    }
    #[inline]
    fn resume_mutator_segment(state: &TransactionStateG<Self>) -> Result<()> {
        state.table_resume_mutator_segment()
    }
    #[inline]
    fn invalidate_mutator(state: &TransactionStateG<Self>) {
        state.table_invalidate_mutator()
    }
    #[inline]
    fn bump_mutator_workspace(state: &TransactionStateG<Self>) {
        state.table_bump_mutator_workspace()
    }
    #[inline]
    fn reset_mutator_workspace(state: &TransactionStateG<Self>) {
        state.table_reset_mutator_workspace()
    }
    #[cfg(not(feature = "transaction-mvcc"))]
    #[inline]
    fn take_read_backoff(state: &mut TransactionStateG<Self>) -> bool {
        state.table_take_read_backoff()
    }
    #[cfg(not(feature = "transaction-mvcc"))]
    #[inline]
    fn restore_read_backoff(state: &mut TransactionStateG<Self>, backoff: bool) {
        state.table_restore_read_backoff(backoff)
    }
    #[cfg(test)]
    fn mutator_segment_active_for_test(state: &TransactionStateG<Self>) -> bool {
        state.table_mutator_segment_active_for_test()
    }
    #[cfg(test)]
    fn mutator_handoffs_for_test(state: &TransactionStateG<Self>) -> u64 {
        state.table_mutator_handoffs_for_test()
    }
}

impl RecoveryAddressing for ObjectTableAddressing {
    fn decode_root_slot(
        _slot: &[u8],
    ) -> Result<Option<(super::direct_address::PersistentDirectRef, super::ObjectId)>> {
        bail!("object-table addressing has no direct root slots")
    }
    #[inline(always)]
    fn prepare_recovered_install(
        _state: &TransactionStateG<Self>,
        _recovered: &RecoveredRegion,
    ) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn install_recovered_staging(
        _install: (),
        _runtime: &TransactionRegionRuntime,
        _staged: &TransactionRegionRuntime,
        _permit: &PersistentGcRegionPermit,
    ) -> Result<()> {
        Ok(())
    }
}

/// Persistent-offset addressing: physical storage offsets with generations.
#[cfg(feature = "transaction-address-offset")]
#[derive(Debug)]
pub(crate) struct PersistentOffset;

#[cfg(feature = "transaction-address-offset")]
impl Addressing for PersistentOffset {
    const KIND: TransactionAddressingMode = TransactionAddressingMode::PersistentOffset;
    const RELOCATION: bool = cfg!(feature = "transaction-gc-offset-moving");
    const MUTABLE_HOMES: bool = true;
    const OUT_OF_PLACE_HISTORY_IN_RECORDS: bool = true;
    const GC_SELECTION_MAGIC: &'static [u8; 8] = if cfg!(feature = "transaction-gc-offset-moving") {
        b"GCSL0009"
    } else {
        b"GCSL0008"
    };
    const GC_CERTIFICATE_MAGIC: &'static [u8; 8] = if cfg!(feature = "transaction-gc-offset-moving")
    {
        b"GCCR0009"
    } else {
        b"GCCR0008"
    };
    const GC_CLOSURE_TAG: &'static [u8] = if cfg!(feature = "transaction-gc-offset-moving") {
        b"wasmtime-transaction-control-closure-v9-normalized-members\0"
    } else {
        b"wasmtime-transaction-control-closure-v8-chain-members\0"
    };
    const CONTROL_CLASS_COUNT: usize = 12;
    const GC_WITNESSES_SURVIVORS: bool = true;
    const GC_COPIES_SURVIVORS: bool = false;
    const GC_CHAIN_MEMBERS: bool = true;
    const GC_MOVING_EPOCH: bool = Self::RELOCATION;
    const ROOT_SLOT_BYTES: usize = 16;
    const EXCEPTION_PAYLOAD_CONVERTS: bool = true;

    type RefBits = wasmtime_environ::TransactionRefBits;
    type Mutator = super::state::DirectMutatorState;
    type StateExt = super::state::DirectStateExt;

    type PreparedCommit = super::state::PreparedDirectCommit;
    type CommitAdmission = super::region_runtime::DirectChainPublicationGuard;
    type Targets = alloc::collections::BTreeMap<super::ObjectId, u64>;
    type PublicationPlan = super::persist::DirectPublicationPlan;
    type RecoveredInstall = super::state::PreparedDirectChainInstall;
    type HomeKey = super::home_versions::DirectHomeKey;
}

/// In-place homes on offsets (design `2026-11-20-inplace-offset-design.md`).
#[cfg(feature = "transaction-address-offset")]
impl HomeAddressing for PersistentOffset {
    /// D1: an existing object is never published out of place, not even by a
    /// commit that promotes objects; its home's after-image names the
    /// promoted records once they are appended (`finalize_home_updates`).
    #[inline(always)]
    fn writes_home_in_place(_commit_promotes: bool) -> bool {
        true
    }
    /// A home is a singleton version chain: the record carries offset
    /// version metadata with no predecessor, and its forward cell is null
    /// (no successor was ever attached).
    fn validate_home_frame(
        read: &mut dyn FnMut(usize, usize) -> Result<Vec<u8>>,
        header_offset: usize,
        record_len: usize,
    ) -> Result<()> {
        super::persist::validate_direct_home_frame(read, header_offset, record_len)
    }
    fn finalize_home_updates(
        state: &mut TransactionStateG<Self>,
        objects: &mut ObjectTable,
        publications: &[PendingPublication],
        markers: &[PendingCommitLogEntry],
        homes: &mut [super::object_table::ObjectHomeUpdate],
    ) -> Result<()> {
        state.finalize_direct_home_images(objects, publications, markers, homes)
    }
}

#[cfg(feature = "transaction-address-offset")]
impl CommitAddressing for PersistentOffset {
    #[inline]
    fn prepare_commit(
        state: &mut TransactionStateG<Self>,
        objects: &ObjectTable,
    ) -> Result<Self::PreparedCommit> {
        state.prepare_direct_commit(objects)
    }
    #[inline]
    fn acquire_commit_admission(
        prepared: &Self::PreparedCommit,
        state: &TransactionStateG<Self>,
        runtime: &TransactionRegionRuntime,
    ) -> Result<Option<Self::CommitAdmission>> {
        prepared.acquire(state, runtime)
    }
    #[inline]
    fn validate_pending_commit(
        prepared: &Self::PreparedCommit,
        state: &TransactionStateG<Self>,
        objects: &ObjectTable,
    ) -> Result<()> {
        prepared.validate_pending(state, objects)
    }
    #[inline]
    fn validate_commit(
        prepared: &Self::PreparedCommit,
        state: &TransactionStateG<Self>,
        publications: &[PendingPublication],
        roots: &PersistentRootDelta,
    ) -> Result<()> {
        prepared.validate(state, publications, roots)
    }
    #[inline]
    fn retain_quarantined_admission(
        state: &mut TransactionStateG<Self>,
        admission: Option<Self::CommitAdmission>,
    ) {
        state.retain_quarantined_direct_commit_admission(admission)
    }
    fn relocation_targets(
        prepared: &Self::PreparedCommit,
        state: &TransactionStateG<Self>,
        publications: &[PendingPublication],
        markers: &[PendingCommitLogEntry],
    ) -> Result<Option<Self::Targets>> {
        let targets = state.direct_publication_targets(publications, markers)?;
        Ok((prepared.rewrites_local_handles() && !targets.is_empty()).then_some(targets))
    }
    #[inline]
    fn publish_relocated<R>(
        store: &mut StoreOpaque,
        targets: &Self::Targets,
        publish: impl FnOnce(&mut TransactionStateG<Self>, &mut ObjectTable) -> Result<R>,
    ) -> Result<R> {
        store.publish_direct_reference_relocation_admitted(targets, publish)
    }
    fn prepare_publication_plan(
        state: &mut TransactionStateG<Self>,
        objects: &ObjectTable,
        stream_id: u32,
        txid: u32,
        publications: &[PendingPublication],
    ) -> Result<Option<Self::PublicationPlan>> {
        if state.durable_log.is_volatile() {
            Ok(None)
        } else {
            Ok(Some(state.prepare_direct_chain_plan(
                objects,
                stream_id,
                txid,
                publications,
            )?))
        }
    }
    fn publish_object_publications<S: DurableSink>(
        sink: &mut S,
        stream_id: u32,
        txid: u32,
        plan: Option<Self::PublicationPlan>,
        publications: &[PendingPublication],
    ) -> Result<Vec<PendingCommitLogEntry>> {
        let mut publisher = StreamPublisher::new(sink, stream_id, txid);
        if let Some(plan) = plan {
            publisher = publisher.with_direct_chain(plan);
        }
        publisher.publish_object_publications_before_commit_with_markers(publications)
    }
    #[inline]
    fn settle_publication(
        state: &mut TransactionStateG<Self>,
        publications: &[PendingPublication],
        result: &Result<Vec<PendingCommitLogEntry>>,
    ) -> Result<()> {
        state.settle_direct_publication(publications, result)
    }
    #[inline]
    fn after_commit_lp(state: &mut TransactionStateG<Self>) -> Result<()> {
        state.commit_owned_direct_chain_after_lp()
    }
    #[inline]
    fn finish_outcome(state: &mut TransactionStateG<Self>) -> Result<()> {
        state.finish_direct_chain_outcome()
    }
    #[inline]
    fn abort_outcome(state: &mut TransactionStateG<Self>) -> Result<()> {
        state.abort_direct_chain_outcome()
    }
    fn preserve_commit_stack_roots(store: &mut StoreOpaque) -> Result<()> {
        if !store.transaction_state().has_transaction_local_objects() {
            // The visitor below never rewrites a slot, and with no transaction-
            // local object its escape marks cannot retain anything (see
            // `finalize_transaction_local_objects_after_promotion`). Keep the
            // walk's configuration preconditions so unsupported Stores still fail.
            store.ensure_transaction_stack_root_capability()?;
            ensure!(
                !store.gc_roots().transaction_raw_callbacks_are_borrowed(),
                "transaction relocation deferred: unchecked callback borrows its raw buffer"
            );
        } else {
            let roots = store.transaction_stack_roots()?;
            // Escaping volatile objects are roots too, even when not reachable from
            // a persistent global. The identity visitor prepares no changed slots.
            let inventory = roots.prepare_fixups(|state, objects, raw| {
                // A persistent word already names a persistent object, which
                // finalization never retains or traverses; resolving it would only
                // take a source lease and mark an inert escape. Every other word
                // (volatile, local, extern) keeps the identity lookup.
                if Self::is_persistent_ref(u64::from(raw)) {
                    return Ok(raw);
                }
                if let Some(object) = state.known_object_id_for_transaction_ref_handle(objects, raw)
                {
                    state.preserve_transaction_object(object)?;
                }
                Ok(raw)
            })?;
            drop(inventory);
        }
        Ok(())
    }
}

#[cfg(feature = "transaction-address-offset")]
impl ReferenceAddressing for PersistentOffset {
    #[inline]
    fn classify_ref(raw: u64) -> Result<RefClass> {
        use super::direct_address::DirectRef;
        Ok(match DirectRef::decode(raw)? {
            DirectRef::Null => RefClass::Null,
            DirectRef::I31(value) => RefClass::I31(value),
            DirectRef::Volatile(handle) => RefClass::Volatile(handle),
            DirectRef::Extern(handle) => RefClass::Extern(handle),
            DirectRef::Persistent(_) => RefClass::Persistent,
        })
    }
    #[inline]
    fn encode_volatile(handle: u32) -> Result<TransactionRefBits> {
        super::direct_address::DirectRef::Volatile(handle).as_raw()
    }
    #[inline]
    fn encode_extern(handle: u32) -> Result<TransactionRefBits> {
        super::direct_address::DirectRef::Extern(handle).as_raw()
    }
    #[inline]
    fn extern_bridge_handle(raw: TransactionRefBits) -> Option<u32> {
        match Self::classify_ref(raw).ok()? {
            RefClass::Extern(handle) => Some(handle),
            _ => None,
        }
    }
    #[inline]
    fn cached_identity(
        state: &mut TransactionStateG<Self>,
        raw: TransactionRefBits,
    ) -> Result<Option<ObjectId>> {
        state.cached_direct_identity(raw)
    }
    #[inline]
    fn persistent_reference_for_object(
        state: &mut TransactionStateG<Self>,
        objects: &mut ObjectTable,
        object: ObjectId,
    ) -> Result<Option<TransactionRefBits>> {
        state.direct_persistent_reference_for_object(objects, object)
    }
    #[inline]
    fn object_id_for_ref(
        state: &TransactionStateG<Self>,
        objects: &ObjectTable,
        raw: TransactionRefBits,
    ) -> Result<ObjectId> {
        state.direct_object_id_for_ref(objects, raw)
    }
    fn detached_volatile_handle(raw: TransactionRefBits) -> Result<u32> {
        match Self::classify_ref(raw)? {
            RefClass::Volatile(handle) => Ok(handle),
            _ => bail!("direct persistent reference requires an attached transaction state"),
        }
    }
    fn live_ref_value(
        state: Option<&TransactionStateG<Self>>,
        objects: &mut ObjectTable,
        raw: u64,
    ) -> Result<Option<ObjectValue>> {
        Ok(Some(match Self::classify_ref(raw)? {
            RefClass::Persistent => {
                let state = state
                    .context("direct persistent reference requires attached transaction state")?;
                ObjectValue::Ref(Some(
                    state.object_id_for_transaction_ref_handle(objects, raw)?,
                ))
            }
            RefClass::Volatile(handle) => ObjectValue::Ref(Some(match state {
                Some(state) => state.object_id_for_transaction_ref_handle(objects, raw)?,
                None => objects.object_id_for_transaction_ref_handle(handle)?,
            })),
            RefClass::I31(value) => ObjectValue::I31(value),
            RefClass::Null => ObjectValue::Ref(None),
            RefClass::Extern(_) => {
                bail!(
                    "transaction extern bridge object fields require a Store-aware durable binding"
                );
            }
        }))
    }
    fn extern_ref_value(store: &mut StoreOpaque, raw: TransactionRefBits) -> Result<ObjectValue> {
        let native = store.direct_extern_native_raw(raw)?;
        let (durable_refs, _, _) = store.transaction_durable_refs_state_and_object_table_mut();
        Ok(ObjectValue::ExternRef(
            durable_refs.resolve_or_register_live_extern_ref(native)?,
        ))
    }
    #[inline]
    fn extern_raw_for_identity(
        store: &mut StoreOpaque,
        identity: DurableExternIdentity,
        _context: &str,
    ) -> Result<TransactionRefBits> {
        store.direct_extern_for_durable_identity(identity)
    }
    #[inline]
    fn refresh_extern_bindings(store: &mut StoreOpaque) -> Result<()> {
        store.refresh_direct_extern_bindings()
    }
    #[inline]
    fn prune_extern_roots(store: &mut StoreOpaque) -> Result<()> {
        store.prune_direct_extern_roots()
    }
    #[inline]
    fn extern_native_raw(store: &mut StoreOpaque, raw: TransactionRefBits) -> Result<u32> {
        store.direct_extern_native_raw(raw)
    }
    fn register_durable_extern(
        store: &mut StoreOpaque,
        raw_gc_ref: u32,
        identity: DurableExternIdentity,
    ) -> Result<()> {
        store.register_direct_durable_extern_ref(raw_gc_ref, identity)
    }
    fn exception_payload_word(store: &mut StoreOpaque, raw: TransactionRefBits) -> Result<u32> {
        let (durable_refs, state, objects) =
            store.transaction_durable_refs_state_and_object_table_mut();
        state.direct_exception_payload_word(objects, raw, |raw| {
            durable_refs.names_registered_live_ref(raw)
        })
    }
    fn exception_payload_ref(store: &mut StoreOpaque, word: u32) -> Result<TransactionRefBits> {
        let (durable_refs, state, objects) =
            store.transaction_durable_refs_state_and_object_table_mut();
        state.direct_exception_payload_ref(objects, word, |raw| {
            durable_refs.names_registered_live_ref(raw)
        })
    }
}

#[cfg(feature = "transaction-address-offset")]
impl MutatorAddressing for PersistentOffset {
    #[inline]
    fn set_mutator_enabled(state: &TransactionStateG<Self>, enabled: bool) -> bool {
        state.set_direct_mutator_enabled(enabled)
    }
    #[inline]
    fn suppress_mutator(state: &TransactionStateG<Self>) {
        state.suppress_direct_mutator()
    }
    #[inline]
    fn suspend_mutator_segment(state: &TransactionStateG<Self>) -> Result<bool> {
        state.suspend_direct_mutator_segment()
    }
    #[inline]
    fn retain_mutator_segment_at_poll(state: &TransactionStateG<Self>) -> bool {
        state.retain_direct_mutator_segment_at_poll()
    }
    #[inline]
    fn resume_mutator_segment(state: &TransactionStateG<Self>) -> Result<()> {
        state.resume_direct_mutator_segment()
    }
    #[inline]
    fn invalidate_mutator(state: &TransactionStateG<Self>) {
        state.invalidate_direct_mutator()
    }
    #[inline]
    fn bump_mutator_workspace(state: &TransactionStateG<Self>) {
        state.bump_direct_mutator_workspace()
    }
    #[inline]
    fn reset_mutator_workspace(state: &TransactionStateG<Self>) {
        state.reset_direct_mutator_workspace()
    }
    #[cfg(test)]
    fn mutator_segment_active_for_test(state: &TransactionStateG<Self>) -> bool {
        state.direct_mutator_segment_active_for_test()
    }
    #[cfg(test)]
    fn mutator_handoffs_for_test(state: &TransactionStateG<Self>) -> u64 {
        state.direct_mutator_handoffs_for_test()
    }
}

#[cfg(feature = "transaction-address-offset")]
impl RecoveryAddressing for PersistentOffset {
    fn validate_survivor_witness(record: &super::persist::GcObjectRecordRef) -> Result<()> {
        ensure!(record.region == 0, "direct GC requires one native region");
        super::direct_address::PersistentDirectRef::new(
            u64::from(record.block) * crate::runtime::vm::block_region::BLOCK_SIZE as u64
                + u64::from(record.offset),
            record.generation,
        )?;
        Ok(())
    }
    fn decode_root_slot(
        slot: &[u8],
    ) -> Result<Option<(super::direct_address::PersistentDirectRef, super::ObjectId)>> {
        use super::direct_address::DirectRef;
        use super::persist::direct_address::{DirectObjectValue, decode_direct_root_slot};
        Ok(match decode_direct_root_slot(slot)? {
            DirectObjectValue::Reference {
                reference: DirectRef::Persistent(reference),
                identity: Some(identity),
            } => Some((reference, identity)),
            _ => None,
        })
    }
    #[inline]
    fn prepare_recovered_install(
        state: &TransactionStateG<Self>,
        recovered: &RecoveredRegion,
    ) -> Result<Self::RecoveredInstall> {
        state.prepare_recovered_direct_chain_install(recovered)
    }
    #[inline]
    fn install_recovered_staging(
        install: Self::RecoveredInstall,
        runtime: &TransactionRegionRuntime,
        staged: &TransactionRegionRuntime,
        permit: &PersistentGcRegionPermit,
    ) -> Result<()> {
        install.install_staging(runtime, staged, permit)
    }
}

/// The addressing mode selected for this build.
#[cfg(feature = "transaction-address-offset")]
pub(crate) type SelectedAddressing = PersistentOffset;
/// The addressing mode selected for this build.
#[cfg(not(feature = "transaction-address-offset"))]
pub(crate) type SelectedAddressing = ObjectTableAddressing;

/// The key the selected mode files in-place homes under.
pub(crate) type SelectedHomeKey = <SelectedAddressing as Addressing>::HomeKey;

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
        == <SelectedAddressing as Addressing>::GC_CHAIN_MEMBERS
);
// Likewise for the GC facts of compatibility rule 5.
const _: () = assert!(
    <SelectedAddressing as Addressing>::GC_WITNESSES_SURVIVORS
        == <SelectedAddressing as Addressing>::KIND.gc_witnesses_survivors()
);
const _: () = assert!(
    <SelectedAddressing as Addressing>::GC_MOVING_EPOCH
        == <SelectedAddressing as Addressing>::KIND.gc_moving_epoch()
);
// Every mode has at least one way to certify a survivor.
const _: () = assert!(
    <SelectedAddressing as Addressing>::GC_WITNESSES_SURVIVORS
        || <SelectedAddressing as Addressing>::GC_COPIES_SURVIVORS
);
// Codegen converts exception payload words exactly when the selected mode's
// fact says so: the generated-code mirror reads the same mode.
const _: () = assert!(
    <SelectedAddressing as Addressing>::EXCEPTION_PAYLOAD_CONVERTS
        == <SelectedAddressing as Addressing>::KIND
            .reference_abi()
            .exception_payload_converts()
);
const _: () = assert!(
    <ObjectTableAddressing as Addressing>::EXCEPTION_PAYLOAD_CONVERTS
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
