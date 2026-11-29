//! Persistent-offset addressing (`PersistentOffset`): references name
//! physical storage offsets with generations. Compiled only into
//! `transaction-address-offset` builds, where it is `SelectedAddressing`.
use super::super::persist::{DurableSink, StreamPublisher};
use super::super::region_runtime::{PersistentGcRegionPermit, TransactionRegionRuntime};
use super::super::state::PersistentRootDelta;
use super::*;
use crate::runtime::vm::RecoveredRegion;

/// Persistent-offset addressing: a reference word ([`OffsetRef`]) can name a
/// persistent record by its physical byte offset in the admitted storage
/// image and the generation of its chunk, so a read finds the record's bytes
/// without an object-table lookup. Implements `Addressing`,
/// `ReferenceAddressing`, `ExternAddressing`, `MutatorAddressing`,
/// `HomeAddressing` (`Key = DirectHomeKey`), `ObjectAccessAddressing`, and
/// `MvccExternAddressing` in MVCC builds.
///
/// **Selected by:** the cargo feature `transaction-address-offset`
/// (`SelectedAddressing`, `TransactionAddressingMode::PersistentOffset`);
/// compiled only into those builds. Not the default.
///
/// **Compared with siblings:** `ObjectTableAddressing` names every object
/// by a handle and resolves it through the object table on every use, and
/// never rewrites a word. Offsets skip that lookup for a persistent word
/// (the object table is still kept for identity, permissions, visibility
/// and layout) and pay for it elsewhere: a word is one alias of an object,
/// so a commit that publishes objects stages a physical version chain and,
/// when it rewrites local handles, relocates them at its commit point
/// (`DirectCommitStaging`), recovery rebuilds the chain index
/// (`DirectRecoveryStaging`), MVCC history
/// lives in superseded records (`OUT_OF_PLACE_HISTORY_IN_RECORDS`), and the
/// GC cannot move a survivor without rewriting every word: it witnesses
/// survivors in place (`OffsetGcFormat`) and moves only in the exclusive
/// moving epoch of `transaction-gc-offset-moving` (`OffsetMovingGcFormat`,
/// `OffsetMovingEpoch`). A durable root slot is 16 bytes (word and cached
/// identity); exception payload fields hold handles, so payload words are
/// converted (`EXCEPTION_PAYLOAD_CONVERTS`).
///
/// **State:** stateless marker. Per-Store state is `DirectMutatorState`
/// (the receiver cache: admitted segment, receivers, frames, selections)
/// behind `TransactionStateG::mutator`, and `DirectStateExt` in
/// `TransactionStateG::ext` (the commit's chain publication, chain bases and
/// source pins, a quarantined commit admission, the exception-payload
/// identity memo).
///
/// **Hot path:** on the Zero offset path. A persistent-word field read
/// decodes the word's low tag bits, then (with `IMMUTABLE_VERSION_RECORDS`: no
/// in-place homes) tries the borrowed read, a linear scan of the mutator's
/// receivers for the raw word under the admitted segment, reached through
/// `&mut` state with no lock; then the managed path (frame and selection
/// cache lookups, each under the mutator mutex, or a resolution under the
/// collective scope; read permission and version check; a selection of at
/// most 32 chain hops); then the leased path, which suspends the segment
/// and takes a fresh user region permit. Undo
/// and Redo builds (in-place homes) always take the leased path. A write
/// first copies the visible source into the workspace. A commit that
/// publishes objects looks up and pins each written object's directory
/// source and waits at the region runtime's direct-chain publication gate
/// (one such commit at a time, under the GC-state mutex and a condvar).
///
/// Manual: M04 4.5 (Addressing component, "Persistent offsets").
#[derive(Debug)]
pub(crate) struct PersistentOffset;

/// The offsets' reference word (`RefWord`, `Addressing::Ref` of
/// [`PersistentOffset`]): a 64-bit tagged word (`direct_address::DirectRef`)
/// that is null, an i31 immediate, a volatile object handle, a Store extern
/// bridge handle, or a persistent record's physical location.
///
/// **Selected by:** `transaction-address-offset`, as `SelectedRef`.
///
/// **Compared with siblings:** `TableRef` (object table) is a 32-bit handle
/// that never names a record. `OffsetRef` names persistent records
/// (`NAMES_PERSISTENT`) and tags bridge handles apart from object handles
/// (`TAGS_EXTERN_BRIDGE`), so it needs the 64-bit reference ABI and a
/// decode of its tag bits before each use, and every word naming a record
/// must be rewritten when the record moves (the moving epoch).
///
/// **State:** field `0`, the `u64` ABI word. Encoding (`DirectRef::decode`,
/// low bits first): `0b10` low bits are a persistent reference (bits 63..51
/// the 13-bit chunk generation, bits 50..2 the 4-byte-aligned byte offset);
/// low bit 1 an i31; 0 null; otherwise bit 63 tags a volatile and bit 62 an
/// extern bridge handle, shifted left by 2. Every bit pattern is a word; an
/// unused pattern fails to decode.
///
/// **Hot path:** a zero-cost `#[repr(transparent)]` wrap; on the Zero
/// offset path.
///
/// Manual: M04 4.5 (Addressing component, "Reference words").
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct OffsetRef(u64);

impl RefWord for OffsetRef {
    type Bits = u64;
    const NAMES_PERSISTENT: bool = true;
    const TAGS_EXTERN_BRIDGE: bool = true;

    #[inline(always)]
    fn from_bits(bits: u64) -> Self {
        Self(bits)
    }
    #[inline(always)]
    fn bits(self) -> u64 {
        self.0
    }
}

const _: () = assert!(core::mem::size_of::<OffsetRef>() == core::mem::size_of::<u64>());

impl Addressing for PersistentOffset {
    const KIND: TransactionAddressingMode = TransactionAddressingMode::PersistentOffset;
    const MUTABLE_HOMES: bool = true;
    const OUT_OF_PLACE_HISTORY_IN_RECORDS: bool = true;
    const ROOT_SLOT_BYTES: usize = 16;

    type Components = super::super::BuildComponents<Self>;
    type Ref = OffsetRef;
    type Mutator = super::super::state::DirectMutatorState;
    type StateExt = super::super::state::DirectStateExt;

    type Commit = DirectCommitStaging;
    type Recovery = DirectRecoveryStaging;
    type Gc = SelectedOffsetGcFormat;
    type MovingEpoch = super::super::moving_epoch::SelectedOffsetMovingEpoch;
}

// Offsets implement every sub-trait (checklist `CompleteAddressing`).
const _: () = assert_complete_addressing::<PersistentOffset>();

/// In-place homes on offsets (design `2026-11-20-inplace-offset-design.md`).
impl HomeAddressing for PersistentOffset {
    type Key = super::super::home_versions::DirectHomeKey;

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
        super::super::persist::validate_direct_home_frame(read, header_offset, record_len)
    }
    fn finalize_home_updates(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        publications: &[PendingPublication],
        markers: &[PendingCommitLogEntry],
        homes: &mut [super::super::object_table::ObjectHomeUpdate],
    ) -> Result<()> {
        state.finalize_direct_home_images(objects, publications, markers, homes)
    }
}

/// The offsets' commit staging (`CommitStaging`, `Addressing::Commit` of
/// [`PersistentOffset`]; `MvccCommitStaging` in MVCC builds): the direct
/// commit's classification and chain admission, the relocation of local
/// handles at the commit point, the physical chain plan of a publication
/// batch, and the settlement of its outcome in the direct-chain registry.
///
/// **Selected by:** `transaction-address-offset`, as `SelectedCommitStaging`.
///
/// **Compared with siblings:** `NoCommitStaging<A>` (object table) stages
/// nothing: identities make every reference survive a commit. Offsets must
/// link each published record to its predecessor in the object's physical
/// version chain and rewrite the stack, global, table and workspace words
/// that name a newly published object, which costs a commit admission. A
/// commit that appends versions to existing objects only excludes the other
/// writers of those objects (per-object gates); one that births objects,
/// relocates local handles or changes roots excludes every other chain
/// publication of the region runtime.
///
/// **State:** stateless marker. The commit's staged state lives in
/// `DirectStateExt` (chain bases, source pins, the pending chain
/// publication, a quarantined admission) and in the associated values:
/// `PreparedDirectCommit` (mode `Volatile`, `NativeNoMove` or
/// `NativeGraph`; the log's plan identity; the transaction; whether local
/// handles are rewritten; the gated objects of a per-object commit),
/// `DirectChainPublicationGuard`, the targets map
/// (object to the reference word of its new record) and
/// `DirectPublicationPlan`.
///
/// **Hot path:** on every Zero offset commit. A volatile-log or no-graph
/// commit takes no admission and no plan. A `NativeGraph` commit does one
/// directory lookup and source pin per written object (`BTreeMap` chain
/// bases) and takes the direct-chain publication gate with a user region
/// permit: shared (one GC-state mutex entry) plus one sharded gate per
/// written object when it only appends to existing chains, so commits of
/// disjoint objects run in parallel; exclusive otherwise (one such commit per
/// region runtime, and none beside a per-object holder). It plans the batch's
/// chain links (reference tails of objects it does not write stop before
/// pending members), and, when it rewrites local handles, freezes Store
/// attachment and relocates words around the commit point.
///
/// Manual: M04 4.5 (Addressing component, "Persistent offsets"); M02 2.3
/// (The commit sequence).
pub(crate) struct DirectCommitStaging;

impl CommitStaging for DirectCommitStaging {
    type Addressing = PersistentOffset;
    type Prepared = super::super::state::PreparedDirectCommit;
    type Admission = super::super::region_runtime::DirectChainPublicationGuard;
    type Targets = alloc::collections::BTreeMap<super::super::ObjectId, u64>;
    type PublicationPlan = super::super::persist::DirectPublicationPlan;

    #[inline]
    fn prepare_commit(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
        objects: &ObjectTable,
    ) -> Result<Self::Prepared> {
        state.prepare_direct_commit(objects)
    }
    #[inline]
    fn acquire_commit_admission(
        prepared: &Self::Prepared,
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        runtime: &TransactionRegionRuntime,
    ) -> Result<Option<Self::Admission>> {
        prepared.acquire(state, runtime)
    }
    #[inline]
    fn validate_pending_commit(
        prepared: &Self::Prepared,
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        objects: &ObjectTable,
    ) -> Result<()> {
        prepared.validate_pending(state, objects)
    }
    #[inline]
    fn validate_commit(
        prepared: &Self::Prepared,
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        publications: &[PendingPublication],
        roots: &PersistentRootDelta,
    ) -> Result<()> {
        prepared.validate(state, publications, roots)
    }
    #[inline]
    fn retain_quarantined_admission(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
        admission: Option<Self::Admission>,
    ) {
        state.retain_quarantined_direct_commit_admission(admission)
    }
    /// Builds the object-to-record map from the append receipts on every
    /// call, but returns it only when the prepared commit rewrites local
    /// handles and the map is non-empty.
    fn relocation_targets(
        prepared: &Self::Prepared,
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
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
        publish: impl FnOnce(
            &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
            &mut ObjectTable,
        ) -> Result<R>,
    ) -> Result<R> {
        store.publish_direct_reference_relocation_admitted(targets, publish)
    }
    /// `None` on a volatile log; otherwise the batch's chain plan
    /// (`prepare_direct_chain_plan`).
    fn prepare_publication_plan(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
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
    /// The shared `StreamPublisher`, with the chain plan attached
    /// (`with_direct_chain`) when there is one.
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
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
        publications: &[PendingPublication],
        result: &Result<Vec<PendingCommitLogEntry>>,
    ) -> Result<()> {
        state.settle_direct_publication(publications, result)
    }
    #[inline]
    fn after_commit_lp(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
    ) -> Result<()> {
        state.commit_owned_direct_chain_after_lp()
    }
    #[inline]
    fn finish_outcome(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
    ) -> Result<()> {
        state.finish_direct_chain_outcome()
    }
    #[inline]
    fn abort_outcome(
        state: &mut TransactionStateG<<Self::Addressing as Addressing>::Components>,
    ) -> Result<()> {
        state.abort_direct_chain_outcome()
    }
    /// Skips persistent words without resolving them (finalization never
    /// retains a persistent object); with no transaction-local object it
    /// walks nothing and only checks the walk's preconditions (stack-root
    /// capability, no borrowed raw callback buffer).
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
                if PersistentOffset::is_persistent_ref(OffsetRef(raw)) {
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

impl ReferenceAddressing for PersistentOffset {
    #[inline]
    fn classify_ref(raw: OffsetRef) -> Result<RefClass> {
        use super::super::direct_address::DirectRef;
        Ok(match DirectRef::decode(raw.0)? {
            DirectRef::Null => RefClass::Null,
            DirectRef::I31(value) => RefClass::I31(value),
            DirectRef::Volatile(handle) => RefClass::Volatile(handle),
            DirectRef::Extern(handle) => RefClass::Extern(handle),
            DirectRef::Persistent(_) => RefClass::Persistent,
        })
    }
    #[inline]
    fn encode_volatile(handle: u32) -> Result<OffsetRef> {
        super::super::direct_address::DirectRef::Volatile(handle)
            .as_raw()
            .map(OffsetRef)
    }
    #[inline]
    fn encode_extern(handle: u32) -> Result<OffsetRef> {
        super::super::direct_address::DirectRef::Extern(handle)
            .as_raw()
            .map(OffsetRef)
    }
    /// `None` for an undecodable word and for every class but
    /// `RefClass::Extern`.
    #[inline]
    fn extern_bridge_handle(raw: OffsetRef) -> Option<u32> {
        match Self::classify_ref(raw).ok()? {
            RefClass::Extern(handle) => Some(handle),
            _ => None,
        }
    }
    /// Overrides the provided body: the identity from the mutator's
    /// receiver cache (`cached_direct_identity`), `None` on a miss or for a
    /// non-persistent word.
    #[inline]
    fn cached_identity(
        state: &mut TransactionStateG<Self::Components>,
        raw: OffsetRef,
    ) -> Result<Option<ObjectId>> {
        state.cached_direct_identity(raw.0)
    }
    /// Overrides the provided body: the word of the object's current record
    /// (`direct_persistent_reference_for_object`), which caches the
    /// record's frame for the reads that follow.
    #[inline]
    fn persistent_reference_for_object(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        object: ObjectId,
    ) -> Result<Option<OffsetRef>> {
        state
            .direct_persistent_reference_for_object(objects, object)
            .map(|raw| raw.map(OffsetRef))
    }
    #[inline]
    fn object_id_for_ref(
        state: &TransactionStateG<Self::Components>,
        objects: &ObjectTable,
        raw: OffsetRef,
    ) -> Result<ObjectId> {
        state.direct_object_id_for_ref(objects, raw.0)
    }
    /// Accepts only a `RefClass::Volatile` word; a persistent word needs the
    /// state's source admission, so it fails here.
    fn detached_volatile_handle(raw: OffsetRef) -> Result<u32> {
        match Self::classify_ref(raw)? {
            RefClass::Volatile(handle) => Ok(handle),
            _ => bail!("direct persistent reference requires an attached transaction state"),
        }
    }
    /// A 16-byte slot (`decode_direct_root_slot`): `Some` only for a
    /// persistent word with its cached identity; null, i31 and any other
    /// decoded value give `None`.
    fn decode_root_slot(
        slot: &[u8],
    ) -> Result<
        Option<(
            super::super::direct_address::PersistentDirectRef,
            super::super::ObjectId,
        )>,
    > {
        use super::super::direct_address::DirectRef;
        use super::super::persist::direct_address::{DirectObjectValue, decode_direct_root_slot};
        Ok(match decode_direct_root_slot(slot)? {
            DirectObjectValue::Reference {
                reference: DirectRef::Persistent(reference),
                identity: Some(identity),
            } => Some((reference, identity)),
            _ => None,
        })
    }
    /// Overrides the provided body. A word that decodes as a direct
    /// reference returns `Some`: a persistent word resolves through the
    /// attached state (an error without one), a volatile word through the
    /// state or the shared object table, and a bridge word fails. An
    /// untagged word wider than 32 bits (low two bits and both handle tag
    /// bits clear) is no direct reference and returns `None`, leaving it to
    /// the ordinary resolution: an untyped element-segment slot holding a
    /// function reference is such a word, a native `VMFuncRef` pointer, which
    /// that resolution decodes. Any other undecodable word is refused here,
    /// a 32-bit GC or extern bridge word included.
    fn live_ref_value(
        state: Option<&TransactionStateG<Self::Components>>,
        objects: &mut ObjectTable,
        raw: OffsetRef,
    ) -> Result<Option<ObjectValue>> {
        let class = match Self::classify_ref(raw) {
            Ok(class) => class,
            Err(_) if raw.0 & 3 == 0 && raw.0 >> 62 == 0 && raw.0 > u64::from(u32::MAX) => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        Ok(Some(match class {
            RefClass::Persistent => {
                let state = state
                    .context("direct persistent reference requires attached transaction state")?;
                ObjectValue::Ref(Some(
                    state.object_id_for_transaction_ref_handle(objects, raw.0)?,
                ))
            }
            RefClass::Volatile(handle) => ObjectValue::Ref(Some(match state {
                Some(state) => state.object_id_for_transaction_ref_handle(objects, raw.0)?,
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
}

impl ExternAddressing for PersistentOffset {
    const EXCEPTION_PAYLOAD_CONVERTS: bool = true;

    /// Resolves the bridge to its native extern (`direct_extern_native_raw`)
    /// and finds or registers its live identity in the durable registry.
    fn extern_ref_value(store: &mut StoreOpaque, raw: OffsetRef) -> Result<ObjectValue> {
        let native = store.direct_extern_native_raw(raw.0)?;
        let (durable_refs, _, _) = store.transaction_durable_refs_state_and_object_table_mut();
        Ok(ObjectValue::ExternRef(
            durable_refs.resolve_or_register_live_extern_ref(native)?,
        ))
    }
    /// Refreshes the bindings, resolves `identity` in the durable registry
    /// and returns a Store extern bridge word for that native extern
    /// (`direct_extern_for_durable_identity`); ignores `context`.
    #[inline]
    fn extern_raw_for_identity(
        store: &mut StoreOpaque,
        identity: DurableExternIdentity,
        _context: &str,
    ) -> Result<OffsetRef> {
        store
            .direct_extern_for_durable_identity(identity)
            .map(OffsetRef)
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
    fn extern_native_raw(store: &mut StoreOpaque, raw: OffsetRef) -> Result<u32> {
        store.direct_extern_native_raw(raw.0)
    }
    /// Registers the binding and keeps an owned root for it for the Store's
    /// lifetime (`register_direct_durable_extern_ref`), so it survives moving
    /// native collections.
    fn register_durable_extern(
        store: &mut StoreOpaque,
        raw_gc_ref: u32,
        identity: DurableExternIdentity,
    ) -> Result<()> {
        store.register_direct_durable_extern_ref(raw_gc_ref, identity)
    }
    /// Maps a persistent word to its object's transaction ref handle
    /// (identities memoized in `DirectStateExt`, at most 1024 entries) and
    /// passes the other classes through.
    fn exception_payload_word(store: &mut StoreOpaque, raw: OffsetRef) -> Result<u32> {
        let (durable_refs, state, objects) =
            store.transaction_durable_refs_state_and_object_table_mut();
        state.direct_exception_payload_word(objects, raw.0, |raw| {
            durable_refs.names_registered_live_ref(raw)
        })
    }
    fn exception_payload_ref(store: &mut StoreOpaque, word: u32) -> Result<OffsetRef> {
        let (durable_refs, state, objects) =
            store.transaction_durable_refs_state_and_object_table_mut();
        state
            .direct_exception_payload_ref(objects, word, |raw| {
                durable_refs.names_registered_live_ref(raw)
            })
            .map(OffsetRef)
    }
}

impl MutatorAddressing for PersistentOffset {
    #[inline]
    fn set_mutator_enabled(state: &TransactionStateG<Self::Components>, enabled: bool) -> bool {
        state.set_direct_mutator_enabled(enabled)
    }
    #[inline]
    fn suppress_mutator(state: &TransactionStateG<Self::Components>) {
        state.suppress_direct_mutator()
    }
    #[inline]
    fn suspend_mutator_segment(state: &TransactionStateG<Self::Components>) -> Result<bool> {
        state.suspend_direct_mutator_segment()
    }
    /// Overrides the provided `false`: keeps the admitted segment across the
    /// poll when its collective admission revalidates in place.
    #[inline]
    fn retain_mutator_segment_at_poll(state: &TransactionStateG<Self::Components>) -> bool {
        state.retain_direct_mutator_segment_at_poll()
    }
    #[inline]
    fn resume_mutator_segment(state: &TransactionStateG<Self::Components>) -> Result<()> {
        state.resume_direct_mutator_segment()
    }
    #[inline]
    fn invalidate_mutator(state: &TransactionStateG<Self::Components>) {
        state.invalidate_direct_mutator()
    }
    #[inline]
    fn bump_mutator_workspace(state: &TransactionStateG<Self::Components>) {
        state.bump_direct_mutator_workspace()
    }
    #[inline]
    fn reset_mutator_workspace(state: &TransactionStateG<Self::Components>) {
        state.reset_direct_mutator_workspace()
    }
    #[cfg(test)]
    fn mutator_segment_active_for_test(state: &TransactionStateG<Self::Components>) -> bool {
        state.direct_mutator_segment_active_for_test()
    }
    #[cfg(test)]
    fn mutator_handoffs_for_test(state: &TransactionStateG<Self::Components>) -> u64 {
        state.direct_mutator_handoffs_for_test()
    }
}

// The offset hooks stay `#[inline(always)]`, unlike the object table's
// (`state/table_mutator.rs`): they reach the direct reads, the fast path of
// every offset struct/array access, and inlining them into the builtins is
// worth exporting the state functions they call.
impl ObjectAccessAddressing for PersistentOffset {
    /// For a persistent word whose object is not yet staged, resolves it and
    /// copies the snapshot-visible source into the write workspace; other
    /// words need nothing.
    #[inline(always)]
    fn prepare_write_source(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        raw: OffsetRef,
    ) -> Result<()> {
        state.prepare_direct_write_source(objects, raw.0)
    }
    /// The direct read of the word's visible record first
    /// (`read_direct_reference_value`: borrowed, managed, then leased path),
    /// answering in the builtin's ABI when it has one; a non-persistent word
    /// or a staged object falls back to `read_object_request` by identity.
    #[inline(always)]
    fn read_field(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        raw: OffsetRef,
        read: ObjectRead,
    ) -> Result<ObjectFieldRead> {
        use super::super::state::DirectReferenceRead;
        let raw = raw.0;
        match state.read_direct_reference_value(objects, raw, read)? {
            Some(
                DirectReferenceRead::ScalarAbi(abi) | DirectReferenceRead::Value(_, Some(abi)),
            ) => Ok(ObjectFieldRead::Abi(abi)),
            Some(DirectReferenceRead::Value(value, None)) => Ok(ObjectFieldRead::Value(value)),
            None => {
                let object = state.object_id_for_transaction_ref_handle(objects, raw)?;
                Ok(ObjectFieldRead::Value(
                    state
                        .read_object_request(objects, object, read)?
                        .into_value()?,
                ))
            }
        }
    }
    #[inline(always)]
    fn read_array_len(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        raw: OffsetRef,
    ) -> Result<usize> {
        let raw = raw.0;
        if let Some(len) = state.read_direct_array_len(objects, raw)? {
            Ok(len)
        } else {
            let object = state.object_id_for_transaction_ref_handle(objects, raw)?;
            state.read_array_len(objects, object)
        }
    }
    /// Reads the whole source payload through its word, copies the range
    /// into a new `Vec`, prepares `dst`'s write source and stages the range
    /// on `dst_object`.
    #[inline(always)]
    fn copy_array_range(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        dst: OffsetRef,
        dst_object: ObjectId,
        dst_index: usize,
        src: OffsetRef,
        src_index: usize,
        len: usize,
    ) -> Result<()> {
        let payload = state.read_payload_from_direct_reference(objects, src.0)?;
        let super::super::ObjectPayload::Array(elements) = payload else {
            bail!("source object is not an array");
        };
        let end = src_index
            .checked_add(len)
            .context("transactional array range overflow")?;
        ensure!(end <= elements.len(), "out of bounds array access");
        let copied = elements[src_index..end].to_vec();
        state.prepare_direct_write_source(objects, dst.0)?;
        state.write_array_range(objects, dst_object, dst_index, copied)
    }
    /// Always `None`: offsets cache inside their direct reads, keyed by
    /// word, not by identity.
    #[inline(always)]
    fn read_cached_object(
        _state: &mut TransactionStateG<Self::Components>,
        _objects: &mut ObjectTable,
        _object: ObjectId,
        _request: ObjectRead,
    ) -> Result<Option<ObjectReadResult>> {
        Ok(None)
    }
    /// Under MVCC the snapshot-visible member of the object's physical chain
    /// (`read_durable_object_at_snapshot`); single-version builds compile to
    /// `None`. Undo/Redo keep an object's later versions in the home version
    /// store, which the visibility layer selects at the snapshot
    /// (`in_place::select`), so they take the chain path only where that
    /// layer is wrong: a snapshot older than the home's birth, or a volatile
    /// history from before a promotion (`in_place_identity_read_needs_word`).
    /// Taking the chain path for every Undo/Redo read cost an MVCC Undo
    /// commit of the profile 50 % at 16 workers (2026-11-28 sweep,
    /// `evidence/sweep-tip/`).
    #[inline(always)]
    fn read_durable_object(
        state: &mut TransactionStateG<Self::Components>,
        objects: &mut ObjectTable,
        object: ObjectId,
        request: ObjectRead,
    ) -> Result<Option<ObjectReadResult>> {
        use crate::runtime::transaction::visibility::{SelectedVisibility, Visibility};
        use crate::runtime::transaction::{LoggingScheme, SelectedLoggingScheme};
        if !<SelectedVisibility as Visibility>::MULTIVERSION {
            return Ok(None);
        }
        if <SelectedLoggingScheme as LoggingScheme>::IN_PLACE_OBJECTS
            && !state.in_place_identity_read_needs_word(object)?
        {
            return Ok(None);
        }
        state.read_durable_object_at_snapshot(objects, object, request)
    }
}

/// The offsets' recovery staging (`RecoveryStaging`, `Addressing::Recovery`
/// of [`PersistentOffset`]): the physical chain index, rebuilt from the
/// recovered region inside scan recovery and installed into the region
/// runtime after it.
///
/// **Selected by:** `transaction-address-offset`, as
/// `SelectedRecoveryStaging`.
///
/// **Compared with siblings:** `NoRecoveryStaging<A>` (object table) does
/// nothing beyond the shared recovery. Offsets also need the direct-chain
/// registry (which records are members of which chain, with their outcomes)
/// and repaired forward cells before user admission reopens, and drop
/// aborted births (rule B).
///
/// **State:** stateless marker; the staged work is the
/// `PreparedDirectChainInstall` passed between the two hooks.
///
/// **Hot path:** cold: once per open of recovered persistent storage.
///
/// Manual: M04 4.5 (Addressing component, "Persistent offsets"); M02 2.4
/// (Recovery entry points).
pub(crate) struct DirectRecoveryStaging;

impl RecoveryStaging for DirectRecoveryStaging {
    type Addressing = PersistentOffset;
    type Install = super::super::state::PreparedDirectChainInstall;

    #[inline]
    fn prepare_recovered_install(
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        recovered: &RecoveredRegion,
    ) -> Result<Self::Install> {
        state.prepare_recovered_direct_chain_install(recovered)
    }
    /// Installs the staged chain registry and forward cells, then counts the
    /// orphan births it dropped in the live runtime's direct-chain counters
    /// (rule B).
    #[inline]
    fn install_recovered_staging(
        install: Self::Install,
        runtime: &TransactionRegionRuntime,
        staged: &TransactionRegionRuntime,
        permit: &PersistentGcRegionPermit,
    ) -> Result<()> {
        let orphans = install.install_staging(runtime, staged, permit)?;
        // Rule B's recovery half, counted by the live runtime's registry.
        runtime.direct_chain().count_orphan_births_dropped(orphans);
        Ok(())
    }
}
