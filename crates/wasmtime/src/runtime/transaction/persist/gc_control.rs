//! Structural codec for flat control batches, not recovery or trim authority.
//!
//! A decoded/closed batch proves framing and SHA-256 integrity only. Its producer
//! must establish complete cumulative capture, committed GCRL2 provenance or
//! selected-format GCIP1 in-place survivor evidence,
//! pinned layouts, resolved undo, and reserved old/new overlap before sealing.
//! No ordinary publication is converted to a certificate here. Root versions
//! and empty replacements survive verbatim; there is no persisted object index.
//!
//! Encoding/hashing is synchronous O(encoded bytes). The accumulator retains
//! O(batch bytes + records) RAM, with no configured cap or spill path. Each frame
//! has checked u32 length (not the unrelated gc_pages 64 KiB limit). Scope in the
//! batch ID names the control publisher; individual payloads retain target scope.

use super::GcCopyCertificate;
use crate::prelude::*;
use crate::runtime::transaction::{
    PersistentRootKey, TableElementKey, pack_persistent_global_root_index,
    pack_persistent_table_root_index, unpack_persistent_global_root_index,
    unpack_persistent_table_root_index,
};
use crate::runtime::vm::{pack_tmemory_size_logical_id, unpack_tmemory_size_logical_id};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use sha2::{Digest, Sha256};

mod direct_chain_members;
pub(crate) use direct_chain_members::ChainMember;

mod endpoints;
pub(crate) use endpoints::{
    AbandonedStream, CapturedEndpoint, CommittedBoundary, MaintenancePrefix,
    MaintenanceReplacement, MaintenanceResume,
};

use crate::runtime::transaction::moving_epoch::{GcMovingEpoch, SelectedMovingEpoch};
use crate::runtime::transaction::{
    Addressing, GcRecordFormat, SelectedAddressing, SelectedGcFormat, TransactionAddressingMode,
};

const SEAL_MAGIC: &[u8; 8] = <SelectedGcFormat as GcRecordFormat>::GC_SELECTION_MAGIC;
const CARRIER_MAGIC: &[u8; 8] = <SelectedGcFormat as GcRecordFormat>::GC_CERTIFICATE_MAGIC;
const DIGEST_DOMAIN: &[u8] = <SelectedGcFormat as GcRecordFormat>::GC_CLOSURE_TAG;
const COMMON_BYTES: usize = 48;
const CARRIER_BYTES: usize = COMMON_BYTES + 16;
pub(crate) const CONTROL_CLASS_COUNT: usize =
    <SelectedGcFormat as GcRecordFormat>::CONTROL_CLASS_COUNT;
const ENVELOPE_BYTES: usize = COMMON_BYTES + 8 + CONTROL_CLASS_COUNT * 8 + 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct ControlScope {
    pub(crate) incarnation_high: u64,
    pub(crate) incarnation_low: u64,
    pub(crate) region: u32,
}
impl ControlScope {
    fn validate(self) -> Result<()> {
        ensure!(
            self.incarnation_high != 0 || self.incarnation_low != 0,
            "zero control scope incarnation"
        );
        Ok(())
    }
    fn encode(self, out: &mut Vec<u8>) {
        put64(out, self.incarnation_high);
        put64(out, self.incarnation_low);
        put32(out, self.region);
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let s = Self {
            incarnation_high: r.u64()?,
            incarnation_low: r.u64()?,
            region: r.u32()?,
        };
        s.validate()?;
        Ok(s)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ControlBatchId {
    pub(crate) scope: ControlScope,
    pub(crate) serial: u64,
    pub(crate) nonce: u64,
}
impl ControlBatchId {
    fn validate(self) -> Result<()> {
        self.scope.validate()?;
        ensure!(
            self.serial != 0 && self.nonce != 0,
            "zero control serial or attempt nonce"
        );
        Ok(())
    }
    fn encode(self, out: &mut Vec<u8>) {
        self.scope.encode(out);
        put64(out, self.serial);
        put64(out, self.nonce);
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let id = Self {
            scope: ControlScope::decode(r)?,
            serial: r.u64()?,
            nonce: r.u64()?,
        };
        id.validate()?;
        Ok(id)
    }
}

/// The control records of the selected addressing's GC moving epoch
/// (`Addressing::MovingEpoch`).
pub(crate) type MovingControl = <SelectedMovingEpoch as GcMovingEpoch>::Control;
type MovingClass = <MovingControl as MovingControlRecords>::Class;

/// Control records that only a moving collector writes: in
/// `transaction-gc-offset-moving` builds the survivor moves, physical roots,
/// moving epoch and trace rebind of `gc_control/moving.rs` (wire classes
/// 7..=10); in every other build [`NoMovingControl`], which has no value, so
/// those builds accept no moving class and the shared codec's moving arms
/// cannot be reached. The codec reaches the records only through these hooks.
///
/// Decides the wire classes, normalized keys and canonical encoding of the
/// moving epoch's control records. The build's implementation is
/// [`MovingControl`] (`GcMovingEpoch::Control` of `SelectedMovingEpoch`).
/// Callers: the shared control codec in this file (`ControlClass`,
/// `ControlPayload`, `ControlCarrier::decode`, the batch accumulator's
/// duplicate-key check) and the staged codec in `gc_control/ranged.rs`
/// (`CarrierDecodeCursor`, read by recovery's control carriers, and the
/// canonical re-encoder of `CarrierBatchVerifier`). Contract: every record
/// round-trips (`decode(class(), encode_into bytes) == self`), its encoding is
/// deterministic (batch digests cover it), staged and one-shot encodings are
/// byte-identical, and decoding fails closed on any byte string the encoder
/// would not produce. Wire classes must not collide with the shared classes
/// 0..=6 and 11.
///
/// # Implementing
///
/// A moving epoch names one as `GcMovingEpoch::Control`: `NoMovingControl`
/// (an empty enum) without one, or the epoch's records in a module compiled
/// only for it (`gc_control/moving.rs`), with wire classes no other control
/// record uses. Checklist: `GcMovingEpoch`'s `# Implementing`, component
/// manual M04 4.10 step 2.
pub(crate) trait MovingControlRecords:
    Clone + core::fmt::Debug + Eq + Send + Sync + 'static
{
    /// The wire classes of these records, carried as
    /// [`ControlClass::Moving`]. `NoMovingControl` uses itself (no value);
    /// the offset moving epoch uses `MovingClass` (`Move`, `PhysicalRoot`,
    /// `MovingEpoch`, `TraceRebind`: wire 7..=10).
    type Class: Copy + core::fmt::Debug + Eq + Send + Sync + 'static;
    /// Normalized duplicate keys, carried as [`PayloadKey::Moving`];
    /// [`PayloadKey`] orders them after chain members and before roots. A
    /// batch admits at most one record per key (the accumulator and the
    /// staged verifier reject duplicates). The offset epoch uses `MovingKey`
    /// (a move per replacement object and version, one epoch record, one
    /// trace rebind); its physical roots use the shared root key space
    /// instead, so a physical root and an ordinary root of the same slot
    /// collide.
    type Key: core::fmt::Debug + Ord;
    /// The state of a record decoded one unit at a time by the staged
    /// decoder (`ranged.rs`, `DecodePhase::Moving`). The offset epoch uses
    /// `PhysicalRootDecode` (a physical root's slots so far).
    type StagedDecode: core::fmt::Debug;

    /// The class a wire value names, if it is one of these records'. Called
    /// by `ControlClass::decode` for every wire value outside the shared
    /// classes; `None` makes the carrier fail with "unknown control carrier
    /// class", which is how a non-moving build refuses moving controls.
    fn class_from_wire(n: u32) -> Option<Self::Class>;
    /// The wire value of a class: the inverse of `class_from_wire`. Called by
    /// `ControlClass::wire`, which writes the carrier's class word and
    /// indexes the envelope's per-class counts, so it must be below
    /// `CONTROL_CLASS_COUNT`.
    fn class_wire(class: Self::Class) -> u32;
    /// The wire class of this record; `class_wire(self.class())` is the
    /// class word its carrier frame stores, and `decode` of that class must
    /// accept the record's encoding. Called by `ControlPayload::class`.
    fn class(&self) -> Self::Class;
    /// The root a record rewrites, for semantic consumers: called by
    /// `ControlPayload::root_key`, which recovery's semantic control
    /// selection (`recovery/control/semantic*.rs`) reads. The offset epoch
    /// returns the key of a `PhysicalRoot` and `None` for its other records.
    fn root_key(&self) -> Option<PersistentRootKey>;
    /// The validated normalized key ([`ControlPayload`]'s `key`). Validates
    /// the record first; `Err` refuses it. Called by `ControlPayload::key`
    /// for validation, framing and the accumulator's duplicate check.
    fn key(&self) -> Result<PayloadKey>;
    /// The exact number of bytes `encode_into` appends for this record (the
    /// payload length the carrier frame records). Validates the record; an
    /// `Err` refuses to frame it. The carrier encoder checks the two agree
    /// ("control carrier encoder length mismatch"). Called through
    /// `ControlPayload::encoded_len` by the carrier encoder and by the batch
    /// accumulator's frame-size check before it retains a record.
    fn encoded_len(&self) -> Result<usize>;
    /// Append the record's canonical payload encoding to `out`, nothing
    /// else: exactly `encoded_len` bytes, deterministic for equal records
    /// (control batch digests cover these bytes). Called by
    /// `ControlPayload::encode_into` when a carrier is encoded, and by the
    /// canonical re-encoder for a record that is not staged.
    fn encode_into(&self, out: &mut Vec<u8>) -> Result<()>;
    /// Decode one complete payload of `class` from `bytes`, the whole payload
    /// the carrier frame delimits (it must reject trailing bytes), and
    /// validate it. The inverse of `encode_into`: recovery reads moving controls
    /// through it, so it must fail closed on anything `encode_into` would not
    /// produce. Called by `ControlPayload::decode`, from the one-shot carrier decoder
    /// (`ControlCarrier::decode`) and from the staged decoder for a
    /// fixed-size class.
    fn decode(class: Self::Class, bytes: &[u8]) -> Result<Self>;

    /// The payload size limit of a fixed-size class (`ranged.rs`): its exact
    /// size, or for a class with several exact forms the largest of them
    /// (`MovingControl`'s `Move`: 332, the selected-member form; the
    /// ordinary form is 288). It is a limit, not an exact size: the staged
    /// decoder rejects a larger frame before [`Self::decode`] copies
    /// anything, and `decode` checks the exact framing. `Err` for a class
    /// that decodes in stages (the offset epoch's `PhysicalRoot`).
    fn fixed_payload_limit(class: Self::Class) -> Result<usize>;
    /// Begin a staged decode after the carrier header; `None` for a
    /// fixed-size class, which then decodes in one step.
    ///
    /// Called by the staged decoder (`CarrierDecodeCursor::step`) for every
    /// moving class before the fixed-size route. A `Some` impl reads and
    /// validates the record's own header from `r` (the offset physical root:
    /// magic, key, version, slot count against the remaining bytes) and
    /// reserves its storage; `Err` fails the carrier.
    fn staged_decode_start(
        class: Self::Class,
        r: &mut Reader<'_>,
    ) -> Result<Option<Self::StagedDecode>>;
    /// Decode one unit at `bytes[*at..]`, advancing `at` past it.
    ///
    /// Called once per staged decoder step while the phase is
    /// `DecodePhase::Moving`; `bytes` is the whole carrier frame.
    /// `Continue` keeps the phase, `Complete` hands the record to the
    /// carrier (it may be returned by a step that consumes nothing, once
    /// every unit is in). Validates each unit (a slot through
    /// `decode_direct_root_slot`); `Err` fails the carrier.
    fn staged_decode_unit(
        staged: Self::StagedDecode,
        bytes: &[u8],
        at: &mut usize,
    ) -> Result<StagedMovingDecode<Self>>;
    /// Whether the canonical encoder emits this record one unit at a time.
    /// Read by the canonical re-encoder of `CarrierBatchVerifier`: `true`
    /// routes the record through [`Self::staged_encode_unit`], `false`
    /// through one [`Self::encode_into`] call. The offset epoch stages only
    /// its `PhysicalRoot`.
    fn encodes_staged(&self) -> bool;
    /// Emit one canonical unit; `false` once the record is complete.
    ///
    /// Called repeatedly by the canonical re-encoder with its cursor:
    /// `phase` is 1 on the first call (emit the record's header, then set
    /// 2) and `at` counts the units emitted since. The concatenated units
    /// must equal the bytes of [`Self::encode_into`], since the verifier
    /// hashes them against the batch digest. `Err` for a record whose
    /// [`Self::encodes_staged`] is `false`.
    fn staged_encode_unit(&self, phase: &mut u8, at: &mut usize, out: &mut Vec<u8>)
    -> Result<bool>;
    /// The key of a record the staged decoder already validated: read by
    /// `CarrierBatchVerifier::push` for its duplicate-key check, instead of
    /// [`Self::key`], which would revalidate (for a physical root, rewalk
    /// every slot). Must equal `key` for the same record.
    fn decoded_key(&self) -> Result<PayloadKey>;
}

/// One step of [`MovingControlRecords::staged_decode_unit`].
pub(crate) enum StagedMovingDecode<M: MovingControlRecords> {
    Continue(M::StagedDecode),
    Complete(M),
}

/// The moving control records of a build without a moving collector: none
/// (`MovingControlRecords`, with `Class`, `Key` and `StagedDecode` all
/// `Self`).
///
/// **Selected by:** `GcMovingEpoch::Control` of `!`, so it is
/// [`MovingControl`] in every build without `transaction-gc-offset-moving`
/// (the object table always; offsets without the moving epoch).
///
/// **Compared with siblings:** `gc_control::moving::MovingControl` (offset
/// moving epoch) encodes four record kinds on wire classes 7..=10. This type
/// has no value: `class_from_wire` returns `None` for every wire value, so a
/// carrier with a moving class fails to decode ("unknown control carrier
/// class"), and every other hook is an empty `match` the compiler proves
/// unreachable.
///
/// An empty enum, not `!`: its values reach the shared codec's moving arms
/// (`ControlClass::wire` and `decode`, `ControlPayload::class` and `decode`,
/// the staged decoder in `ranged.rs`), and rustc reports each use of an
/// expression of type `!` as unreachable code (ten `unreachable_code`
/// warnings in every non-moving build); an empty enum is as uninhabited but
/// is not treated as divergent.
///
/// **State:** uninhabited (no variants).
///
/// **Hot path:** none; the GC control codec's moving arms compile to nothing.
///
/// Manual: M03 3.4.7 (Post-mark maintenance); M04 4.10 step 2.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum NoMovingControl {}

impl MovingControlRecords for NoMovingControl {
    type Class = Self;
    type Key = Self;
    type StagedDecode = Self;

    /// Always `None`: a non-moving build refuses every moving wire class.
    fn class_from_wire(_: u32) -> Option<Self> {
        None
    }
    fn class_wire(class: Self) -> u32 {
        match class {}
    }
    fn class(&self) -> Self {
        match *self {}
    }
    fn root_key(&self) -> Option<PersistentRootKey> {
        match *self {}
    }
    fn key(&self) -> Result<PayloadKey> {
        match *self {}
    }
    fn encoded_len(&self) -> Result<usize> {
        match *self {}
    }
    fn encode_into(&self, _: &mut Vec<u8>) -> Result<()> {
        match *self {}
    }
    fn decode(class: Self, _: &[u8]) -> Result<Self> {
        match class {}
    }
    fn fixed_payload_limit(class: Self) -> Result<usize> {
        match class {}
    }
    fn staged_decode_start(class: Self, _: &mut Reader<'_>) -> Result<Option<Self>> {
        match class {}
    }
    fn staged_decode_unit(
        staged: Self,
        _: &[u8],
        _: &mut usize,
    ) -> Result<StagedMovingDecode<Self>> {
        match staged {}
    }
    fn encodes_staged(&self) -> bool {
        match *self {}
    }
    fn staged_encode_unit(&self, _: &mut u8, _: &mut usize, _: &mut Vec<u8>) -> Result<bool> {
        match *self {}
    }
    fn decoded_key(&self) -> Result<PayloadKey> {
        match *self {}
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ControlClass {
    Copy,
    Global,
    Table,
    Size,
    Cut,
    Floors,
    CaptureContract,
    /// Wire classes 7..=10, in builds with a moving collector.
    Moving(MovingClass),
    ChainMember,
}
impl ControlClass {
    /// The class's wire value, which also indexes envelope counts.
    pub(crate) fn wire(self) -> u32 {
        match self {
            Self::Copy => 0,
            Self::Global => 1,
            Self::Table => 2,
            Self::Size => 3,
            Self::Cut => 4,
            Self::Floors => 5,
            Self::CaptureContract => 6,
            Self::Moving(class) => MovingControl::class_wire(class),
            Self::ChainMember => 11,
        }
    }
    fn decode(n: u32) -> Result<Self> {
        Ok(match n {
            0 => Self::Copy,
            1 => Self::Global,
            2 => Self::Table,
            3 => Self::Size,
            4 => Self::Cut,
            5 => Self::Floors,
            6 => Self::CaptureContract,
            11 if SelectedAddressing::KIND == TransactionAddressingMode::PersistentOffset => {
                Self::ChainMember
            }
            n => match MovingControl::class_from_wire(n) {
                Some(class) => Self::Moving(class),
                None => bail!("unknown control carrier class"),
            },
        })
    }
}

/// Untrusted wire position. It is not a CertifiedStreamStart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ControlLogPosition {
    pub(crate) block: u32,
    pub(crate) generation: u32,
    pub(crate) sequence: u32,
    pub(crate) entry: u32,
}
impl ControlLogPosition {
    fn encode(self, out: &mut Vec<u8>) {
        for n in [self.block, self.generation, self.sequence, self.entry] {
            put32(out, n);
        }
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            block: r.u32()?,
            generation: r.u32()?,
            sequence: r.u32()?,
            entry: r.u32()?,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ControlResume {
    RetainedBoundary(ControlLogPosition),
    RetiredThroughBlock { first_retained: ControlLogPosition },
    FullyRetiredEmpty { next_log_sequence: u32 },
}

/// `closed.entry` is exclusive, after a real final LP, never an append offset.
/// Scope/stream apply to both positions. Empty never-committed streams cannot be
/// encoded as this type: CaptureContract records those as GenesisRetained.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ControlCut {
    pub(crate) scope: ControlScope,
    pub(crate) stream: u32,
    pub(crate) closed: ControlLogPosition,
    pub(crate) final_txid: u32,
    pub(crate) application_commits: u64,
    /// Allocation high-water marks, independent of whether log blocks survive.
    pub(crate) next_object_data_sequence: u32,
    pub(crate) next_undo_data_sequence: u32,
    pub(crate) resume: ControlResume,
}
impl ControlCut {
    fn validate(&self) -> Result<()> {
        self.scope.validate()?;
        ensure!(
            self.closed.entry > 0 && self.final_txid <= u32::MAX >> 1,
            "control cut does not encode a closed transaction"
        );
        match self.resume {
            ControlResume::RetainedBoundary(p) => ensure!(
                p == self.closed,
                "retained control boundary differs from closed position"
            ),
            ControlResume::RetiredThroughBlock { first_retained: p } => {
                ensure!(
                    p.entry == 0 && self.closed.sequence.checked_add(1) == Some(p.sequence),
                    "retired control boundary lacks exact successor"
                );
            }
            ControlResume::FullyRetiredEmpty {
                next_log_sequence, ..
            } => ensure!(
                self.closed.sequence.checked_add(1) == Some(next_log_sequence),
                "empty control boundary lacks exact next log sequence"
            ),
        }
        Ok(())
    }
    fn encoded_len(&self) -> usize {
        20 + 4
            + 16
            + 4
            + 8
            + 8
            + 4
            + match self.resume {
                ControlResume::FullyRetiredEmpty { .. } => 4,
                _ => 16,
            }
    }
    fn encode(&self, out: &mut Vec<u8>) {
        self.scope.encode(out);
        put32(out, self.stream);
        self.closed.encode(out);
        put32(out, self.final_txid);
        put64(out, self.application_commits);
        put32(out, self.next_object_data_sequence);
        put32(out, self.next_undo_data_sequence);
        match self.resume {
            ControlResume::RetainedBoundary(p) => {
                put32(out, 0);
                p.encode(out);
            }
            ControlResume::RetiredThroughBlock { first_retained } => {
                put32(out, 1);
                first_retained.encode(out);
            }
            ControlResume::FullyRetiredEmpty { next_log_sequence } => {
                put32(out, 2);
                put32(out, next_log_sequence);
            }
        }
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let scope = ControlScope::decode(r)?;
        let stream = r.u32()?;
        let closed = ControlLogPosition::decode(r)?;
        let final_txid = r.u32()?;
        let application_commits = r.u64()?;
        let next_object_data_sequence = r.u32()?;
        let next_undo_data_sequence = r.u32()?;
        let resume = match r.u32()? {
            0 => ControlResume::RetainedBoundary(ControlLogPosition::decode(r)?),
            1 => ControlResume::RetiredThroughBlock {
                first_retained: ControlLogPosition::decode(r)?,
            },
            2 => ControlResume::FullyRetiredEmpty {
                next_log_sequence: r.u32()?,
            },
            _ => bail!("unknown control resume mode"),
        };
        let cut = Self {
            scope,
            stream,
            closed,
            final_txid,
            application_commits,
            next_object_data_sequence,
            next_undo_data_sequence,
            resume,
        };
        cut.validate()?;
        Ok(cut)
    }
}

/// Structural capture inventory, never permission to skip a prefix. The sole
/// dependency mode pins immutable layouts and PGC authority. Full completed-
/// epoch replacement and PGC/control rollover remain required future work.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CaptureContract {
    pub(crate) regions: Vec<ControlScope>,
    pub(crate) streams: Vec<CapturedStream>,
    pub(crate) dependencies: CaptureDependencyPolicy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CaptureDependencyPolicy {
    RetainImmutableLayoutsAndPgc,
    RetainImmutableLayouts,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CapturedStream {
    pub(crate) scope: ControlScope,
    /// Base transaction stream ID. Object and undo data namespaces are separate
    /// physical streams, tagged 0x40000000 and 0x80000000 respectively.
    pub(crate) stream: u32,
    pub(crate) state: CapturedStreamState,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CapturedStreamState {
    Abandoned(AbandonedStream),
    SupersededPrefix(MaintenancePrefix),
    /// For retained maintenance namespaces this is an observation, not a cut
    /// permission. The semantic namespace policy must check it before use.
    Closed(ControlCut),
    /// No covered prefix. Recovery must start at sequence zero and retain all
    /// genesis history. None records explicitly unallocated log state; it never
    /// means an omitted stream is new. These are captured allocation floors,
    /// not an instruction to skip retained log/data bytes.
    GenesisRetained {
        first_log: Option<ControlLogPosition>,
        next_log_sequence: u32,
        next_object_data_sequence: u32,
        next_undo_data_sequence: u32,
    },
}

impl CapturedStream {
    fn validate(&self) -> Result<()> {
        self.scope.validate()?;
        ensure!(
            self.stream <= 0x3fff_ffff,
            "capture stream is not a base log namespace"
        );
        match &self.state {
            CapturedStreamState::Abandoned(a) => {
                a.validate()?;
                ensure!(
                    crate::runtime::vm::block_region::is_application_log_stream(self.stream),
                    "abandoned endpoint is not an application stream"
                );
            }
            CapturedStreamState::SupersededPrefix(p) => {
                p.validate()?;
                let expected = match p.replacement {
                    MaintenanceReplacement::Pgc { .. } => super::gc_pages::PAGED_GC_STREAM,
                    MaintenanceReplacement::PreviousControl => {
                        crate::runtime::vm::block_region::GC_CONTROL_STREAM
                    }
                    MaintenanceReplacement::PreviousCarriers => {
                        crate::runtime::vm::block_region::GC_CARRIER_STREAM
                    }
                };
                ensure!(
                    self.stream == expected,
                    "maintenance replacement namespace mismatch"
                );
            }
            CapturedStreamState::Closed(cut) => {
                cut.validate()?;
                ensure!(
                    cut.scope == self.scope && cut.stream == self.stream,
                    "capture closed scope/stream mismatch"
                );
            }
            CapturedStreamState::GenesisRetained {
                first_log,
                next_log_sequence,
                ..
            } => match first_log {
                Some(p) => ensure!(
                    p.sequence == 0 && p.entry == 0 && *next_log_sequence > 0,
                    "capture genesis anchor must start at sequence zero"
                ),
                None => ensure!(
                    *next_log_sequence == 0,
                    "unallocated genesis log has a nonzero sequence floor"
                ),
            },
        }
        Ok(())
    }
    fn encoded_len(&self) -> usize {
        28 + match &self.state {
            CapturedStreamState::Abandoned(a) => a.encoded_len(),
            CapturedStreamState::SupersededPrefix(p) => p.encoded_len(),
            CapturedStreamState::Closed(c) => c.encoded_len(),
            CapturedStreamState::GenesisRetained { first_log, .. } => {
                16 + if first_log.is_some() { 16 } else { 0 }
            }
        }
    }
    fn encode(&self, out: &mut Vec<u8>) {
        self.scope.encode(out);
        put32(out, self.stream);
        match &self.state {
            CapturedStreamState::Abandoned(a) => {
                put32(out, 2);
                a.encode(out);
            }
            CapturedStreamState::SupersededPrefix(p) => {
                put32(out, 3);
                p.encode(out);
            }
            CapturedStreamState::Closed(c) => {
                put32(out, 0);
                c.encode(out);
            }
            CapturedStreamState::GenesisRetained {
                first_log,
                next_log_sequence,
                next_object_data_sequence,
                next_undo_data_sequence,
            } => {
                put32(out, 1);
                put32(out, u32::from(first_log.is_some()));
                if let Some(p) = first_log {
                    p.encode(out);
                }
                put32(out, *next_log_sequence);
                put32(out, *next_object_data_sequence);
                put32(out, *next_undo_data_sequence);
            }
        }
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let scope = ControlScope::decode(r)?;
        let stream = r.u32()?;
        let state = match r.u32()? {
            0 => CapturedStreamState::Closed(ControlCut::decode(r)?),
            1 => {
                let first_log = match r.u32()? {
                    0 => None,
                    1 => Some(ControlLogPosition::decode(r)?),
                    _ => bail!("unknown capture genesis anchor tag"),
                };
                CapturedStreamState::GenesisRetained {
                    first_log,
                    next_log_sequence: r.u32()?,
                    next_object_data_sequence: r.u32()?,
                    next_undo_data_sequence: r.u32()?,
                }
            }
            2 => CapturedStreamState::Abandoned(AbandonedStream::decode(r)?),
            3 => CapturedStreamState::SupersededPrefix(MaintenancePrefix::decode(r)?),
            _ => bail!("unknown captured stream state"),
        };
        let value = Self {
            scope,
            stream,
            state,
        };
        value.validate()?;
        Ok(value)
    }
}

impl CaptureContract {
    fn validate(&self) -> Result<()> {
        ensure!(!self.regions.is_empty(), "empty capture region inventory");
        for (index, scope) in self.regions.iter().enumerate() {
            validate_capture_region(index.checked_sub(1).map(|i| &self.regions[i]), *scope)?;
        }
        for (index, stream) in self.streams.iter().enumerate() {
            validate_capture_stream(
                index.checked_sub(1).map(|i| &self.streams[i]),
                stream,
                self.dependencies,
                self.regions.contains(&stream.scope),
            )?;
        }
        Ok(())
    }
    fn encoded_len(&self) -> Result<usize> {
        self.validate()?;
        u32::try_from(self.regions.len())?;
        u32::try_from(self.streams.len())?;
        let mut len = 12usize
            .checked_add(
                self.regions
                    .len()
                    .checked_mul(20)
                    .context("capture region length overflow")?,
            )
            .context("capture length overflow")?;
        for stream in &self.streams {
            len = len
                .checked_add(4)
                .and_then(|n| n.checked_add(stream.encoded_len()))
                .context("capture length overflow")?;
        }
        u32::try_from(len)?;
        Ok(len)
    }
    fn encode(&self, out: &mut Vec<u8>) {
        match self.dependencies {
            CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc => put32(out, 0),
            CaptureDependencyPolicy::RetainImmutableLayouts => put32(out, 1),
        }
        put32(out, self.regions.len() as u32);
        for scope in &self.regions {
            scope.encode(out);
        }
        put32(out, self.streams.len() as u32);
        for stream in &self.streams {
            put32(out, stream.encoded_len() as u32);
            stream.encode(out);
        }
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let dependencies = match r.u32()? {
            0 => CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
            1 => CaptureDependencyPolicy::RetainImmutableLayouts,
            _ => bail!("unknown capture dependency policy"),
        };
        let region_count = r.u32()? as usize;
        let region_bytes = r.take(
            region_count
                .checked_mul(20)
                .context("capture region length overflow")?,
        )?;
        let stream_count = r.u32()? as usize;
        // Validate every variable frame BEFORE count-directed allocation. This
        // also rejects malformed later entries without allocating earlier ones.
        let stream_bytes = r.take(r.remaining())?;
        let mut check = Reader::new(stream_bytes);
        ensure!(
            stream_count <= stream_bytes.len() / 48,
            "capture stream count/length mismatch"
        );
        for _ in 0..stream_count {
            let n = check.u32()? as usize;
            let mut item = Reader::new(check.take(n)?);
            CapturedStream::decode(&mut item)?;
            item.end()?;
        }
        check.end()?;
        let mut regions = Vec::new();
        regions
            .try_reserve_exact(region_count)
            .context("capture region allocation failed")?;
        let mut rr = Reader::new(region_bytes);
        for _ in 0..region_count {
            regions.push(ControlScope::decode(&mut rr)?);
        }
        let mut streams = Vec::new();
        streams
            .try_reserve_exact(stream_count)
            .context("capture stream allocation failed")?;
        let mut sr = Reader::new(stream_bytes);
        for _ in 0..stream_count {
            let n = sr.u32()? as usize;
            streams.push(CapturedStream::decode(&mut Reader::new(sr.take(n)?))?);
        }
        let contract = Self {
            regions,
            streams,
            dependencies,
        };
        contract.validate()?;
        Ok(contract)
    }
}

/// Scalar authority for one target namespace; no per-ObjectId version map.
/// Values must be backed by committed evidence at semantic capture, not merely
/// process-local reservations. Version floors derive from surviving records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ControlFloors {
    pub(crate) scope: ControlScope,
    pub(crate) next_object_id: u64,
    pub(crate) next_stream_id: u32,
    pub(crate) next_copy_serial: u64,
    pub(crate) next_control_serial: u64,
    pub(crate) next_attempt_nonce: u64,
    pub(crate) next_gc_epoch: u64,
    pub(crate) application_commits: u64,
    /// Commits whose stream descriptors have been safely forgotten.
    pub(crate) forgotten_application_commits: u64,
}
impl ControlFloors {
    fn validate(&self) -> Result<()> {
        self.scope.validate()?;
        ensure!(
            self.forgotten_application_commits <= self.application_commits,
            "anonymous commits exceed total commits"
        );
        ensure!(
            self.next_object_id <= 1u64 << 60,
            "control object allocation frontier overflow"
        );
        Ok(())
    }
    fn encode(&self, out: &mut Vec<u8>) {
        self.scope.encode(out);
        put64(out, self.next_object_id);
        put32(out, self.next_stream_id);
        for n in [
            self.next_copy_serial,
            self.next_control_serial,
            self.next_attempt_nonce,
            self.next_gc_epoch,
            self.application_commits,
            self.forgotten_application_commits,
        ] {
            put64(out, n);
        }
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let f = Self {
            scope: ControlScope::decode(r)?,
            next_object_id: r.u64()?,
            next_stream_id: r.u32()?,
            next_copy_serial: r.u64()?,
            next_control_serial: r.u64()?,
            next_attempt_nonce: r.u64()?,
            next_gc_epoch: r.u64()?,
            application_commits: r.u64()?,
            forgotten_application_commits: r.u64()?,
        };
        f.validate()?;
        Ok(f)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ControlPayload {
    /// Compile-selected survivor bytes: GCRL2 copy or GCIP1 in-place witness.
    /// Framing alone grants neither commitment nor physical body validation.
    Copy([u8; GcCopyCertificate::ENCODED_LEN]),
    ChainMember(ChainMember),
    /// A record of the moving GC epoch ([`MovingControlRecords`]).
    Moving(MovingControl),
    Global {
        instance: Option<u32>,
        index: u32,
        version: u32,
        roots: Vec<u64>,
    },
    Table {
        instance: Option<u32>,
        table: u32,
        element: u64,
        version: u32,
        roots: Vec<u64>,
    },
    Size {
        instance: Option<u32>,
        memory: u32,
        version: u32,
        pages: u64,
    },
    Cut(ControlCut),
    Floors(ControlFloors),
    CaptureContract(CaptureContract),
}

#[derive(Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum PayloadKey {
    CopySerial(ControlScope, u64),
    ChainMember(u32, u32, u32, u32),
    Moving(<MovingControl as MovingControlRecords>::Key),
    Root(u32, u64),
    Size(u64),
    Cut(ControlScope, u32),
    Floors(ControlScope),
    CaptureContract,
}
impl ControlPayload {
    /// Typed ABI key for semantic consumers outside the transaction module.
    pub(crate) fn root_key(&self) -> Result<Option<PersistentRootKey>> {
        Ok(match self {
            Self::Moving(record) => record.root_key(),
            Self::Global {
                instance, index, ..
            } => Some(unpack_persistent_global_root_index(
                pack_persistent_global_root_index(*instance, *index)?,
            )?),
            Self::Table {
                instance,
                table,
                element,
                ..
            } => Some(unpack_persistent_table_root_index(
                pack_persistent_table_root_index(TableElementKey {
                    instance: *instance,
                    table_index: *table,
                    element_index: *element,
                })?,
            )?),
            _ => None,
        })
    }
    pub(crate) fn class(&self) -> ControlClass {
        match self {
            Self::Copy(_) => ControlClass::Copy,
            Self::ChainMember(_) => ControlClass::ChainMember,
            Self::Moving(record) => ControlClass::Moving(record.class()),
            Self::Global { .. } => ControlClass::Global,
            Self::Table { .. } => ControlClass::Table,
            Self::Size { .. } => ControlClass::Size,
            Self::Cut(_) => ControlClass::Cut,
            Self::Floors(_) => ControlClass::Floors,
            Self::CaptureContract(_) => ControlClass::CaptureContract,
        }
    }
    fn key(&self) -> Result<PayloadKey> {
        Ok(match self {
            Self::ChainMember(member) => {
                member.validate()?;
                let r = member.reference;
                PayloadKey::ChainMember(r.region, r.block, r.offset, r.generation)
            }
            Self::Moving(record) => record.key()?,
            Self::Copy(bytes) => {
                let c = GcCopyCertificate::decode(bytes)?;
                PayloadKey::CopySerial(
                    ControlScope {
                        incarnation_high: c.expected.incarnation_high,
                        incarnation_low: c.expected.incarnation_low,
                        region: c.expected.region,
                    },
                    c.serial,
                )
            }
            Self::Global {
                instance, index, ..
            } => PayloadKey::Root(
                ControlClass::Global.wire(),
                pack_persistent_global_root_index(*instance, *index)?,
            ),
            Self::Table {
                instance,
                table,
                element,
                ..
            } => PayloadKey::Root(
                ControlClass::Table.wire(),
                pack_persistent_table_root_index(TableElementKey {
                    instance: *instance,
                    table_index: *table,
                    element_index: *element,
                })?,
            ),
            Self::Size {
                instance, memory, ..
            } => PayloadKey::Size(pack_tmemory_size_logical_id(*instance, *memory)?),
            Self::Cut(c) => PayloadKey::Cut(c.scope, c.stream),
            Self::Floors(f) => PayloadKey::Floors(f.scope),
            Self::CaptureContract(_) => PayloadKey::CaptureContract,
        })
    }
    fn validate(&self) -> Result<()> {
        self.key()?;
        match self {
            Self::Global { roots, .. } | Self::Table { roots, .. } => {
                for (index, id) in roots.iter().enumerate() {
                    validate_control_root(index.checked_sub(1).map(|i| roots[i]), *id)?;
                }
                if matches!(self, Self::Global { .. }) {
                    ensure!(roots.len() <= 1, "control global has multiple roots");
                }
            }
            Self::Cut(c) => c.validate()?,
            Self::Floors(f) => f.validate()?,
            Self::CaptureContract(c) => c.validate()?,
            _ => {}
        }
        Ok(())
    }
    fn encoded_len(&self) -> Result<usize> {
        self.validate()?;
        let n = match self {
            Self::Copy(_) => GcCopyCertificate::ENCODED_LEN,
            Self::ChainMember(_) => ChainMember::ENCODED_LEN,
            Self::Moving(record) => record.encoded_len()?,
            Self::Global { roots, .. } | Self::Table { roots, .. } => 16usize
                .checked_add(
                    roots
                        .len()
                        .checked_mul(8)
                        .context("control roots length overflow")?,
                )
                .context("control roots length overflow")?,
            Self::Size { .. } => 20,
            Self::Cut(c) => c.encoded_len(),
            Self::Floors(_) => 80,
            Self::CaptureContract(c) => c.encoded_len()?,
        };
        u32::try_from(n).context("control payload exceeds u32 framing")?;
        Ok(n)
    }
    fn encode_into(&self, out: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::Copy(b) => out.extend_from_slice(b),
            Self::ChainMember(member) => out.extend_from_slice(&member.encode()?),
            Self::Moving(record) => record.encode_into(out)?,
            Self::Global {
                instance,
                index,
                version,
                roots,
            } => encode_roots(
                out,
                pack_persistent_global_root_index(*instance, *index)?,
                *version,
                roots,
            )?,
            Self::Table {
                instance,
                table,
                element,
                version,
                roots,
            } => encode_roots(
                out,
                pack_persistent_table_root_index(TableElementKey {
                    instance: *instance,
                    table_index: *table,
                    element_index: *element,
                })?,
                *version,
                roots,
            )?,
            Self::Size {
                instance,
                memory,
                version,
                pages,
            } => {
                put64(out, pack_tmemory_size_logical_id(*instance, *memory)?);
                put32(out, *version);
                put64(out, *pages);
            }
            Self::Cut(c) => c.encode(out),
            Self::Floors(f) => f.encode(out),
            Self::CaptureContract(c) => c.encode(out),
        }
        Ok(())
    }
    fn decode(class: ControlClass, bytes: &[u8]) -> Result<Self> {
        let mut r = Reader::new(bytes);
        let payload = match class {
            ControlClass::ChainMember => {
                Self::ChainMember(ChainMember::decode(r.take(bytes.len())?)?)
            }
            ControlClass::Moving(class) => {
                Self::Moving(MovingControl::decode(class, r.take(bytes.len())?)?)
            }
            ControlClass::Copy => {
                ensure!(
                    bytes.len() == GcCopyCertificate::ENCODED_LEN,
                    "invalid carried certificate length"
                );
                let b = r.take(bytes.len())?.try_into().unwrap();
                Self::Copy(b)
            }
            ControlClass::Global | ControlClass::Table => {
                let packed = r.u64()?;
                let version = r.u32()?;
                let count = r.u32()? as usize;
                // Check exact framing before any count-directed allocation.
                ensure!(
                    count.checked_mul(8) == Some(r.remaining()),
                    "invalid control root count/length"
                );
                let key = if class == ControlClass::Global {
                    unpack_persistent_global_root_index(packed)?
                } else {
                    unpack_persistent_table_root_index(packed)?
                };
                ensure!(
                    class != ControlClass::Global || count <= 1,
                    "control global has multiple roots"
                );
                let mut roots = Vec::new();
                roots
                    .try_reserve_exact(count)
                    .context("control roots allocation failed")?;
                for _ in 0..count {
                    roots.push(r.u64()?);
                }
                match key {
                    PersistentRootKey::Global {
                        instance,
                        global_index,
                    } => Self::Global {
                        instance,
                        index: global_index,
                        version,
                        roots,
                    },
                    PersistentRootKey::TableElement(k) => Self::Table {
                        instance: k.instance,
                        table: k.table_index,
                        element: k.element_index,
                        version,
                        roots,
                    },
                    _ => bail!("unsupported control root key"),
                }
            }
            ControlClass::Size => {
                let (instance, memory) = unpack_tmemory_size_logical_id(r.u64()?)?;
                Self::Size {
                    instance,
                    memory,
                    version: r.u32()?,
                    pages: r.u64()?,
                }
            }
            ControlClass::Cut => Self::Cut(ControlCut::decode(&mut r)?),
            ControlClass::Floors => Self::Floors(ControlFloors::decode(&mut r)?),
            ControlClass::CaptureContract => {
                Self::CaptureContract(CaptureContract::decode(&mut r)?)
            }
        };
        r.end()?;
        payload.validate()?;
        Ok(payload)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ControlCarrier {
    pub(crate) id: ControlBatchId,
    /// One-based contiguous ordinal, independent of LP transaction identity.
    pub(crate) ordinal: u64,
    pub(crate) payload: ControlPayload,
}
impl ControlCarrier {
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        self.id.validate()?;
        ensure!(self.ordinal > 0, "zero control ordinal");
        let n = self.payload.encoded_len()?;
        let len = CARRIER_BYTES
            .checked_add(n)
            .context("control frame overflow")?;
        let mut out = frame(CARRIER_MAGIC, len, self.id)?;
        put64(&mut out, self.ordinal);
        put32(&mut out, self.payload.class().wire());
        put32(&mut out, u32::try_from(n)?);
        self.payload.encode_into(&mut out)?;
        ensure!(out.len() == len, "control carrier encoder length mismatch");
        Ok(out)
    }
    /// Decode one complete LP payload: one or more self-delimiting frames.
    /// Grouping does not change individual frames or the canonical batch digest.
    /// No partially decoded group is returned after a malformed later frame.
    pub(crate) fn decode_group(mut bytes: &[u8]) -> Result<Vec<Self>> {
        ensure!(!bytes.is_empty(), "empty control carrier group");
        let mut carriers: Vec<Self> = Vec::new();
        while !bytes.is_empty() {
            let length = bytes.get(8..12).context("truncated control group frame")?;
            let length = u32::from_le_bytes(length.try_into().unwrap()) as usize;
            ensure!(
                length >= CARRIER_BYTES,
                "invalid control group frame length"
            );
            let frame = bytes
                .get(..length)
                .context("truncated control group frame")?;
            let carrier = Self::decode(frame)?;
            if let Some(previous) = carriers.last() {
                ensure!(
                    carrier.id == previous.id
                        && previous.ordinal.checked_add(1) == Some(carrier.ordinal),
                    "control group identity or ordinal mismatch"
                );
            }
            carriers
                .try_reserve(1)
                .context("cannot reserve control group frames")?;
            carriers.push(carrier);
            bytes = &bytes[length..];
        }
        Ok(carriers)
    }
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        let (mut r, id) = read_frame(bytes, CARRIER_MAGIC)?;
        let ordinal = r.u64()?;
        ensure!(ordinal > 0, "zero control ordinal");
        let class = ControlClass::decode(r.u32()?)?;
        let n = r.u32()? as usize;
        ensure!(n == r.remaining(), "control payload length mismatch");
        let payload = ControlPayload::decode(class, r.take(n)?)?;
        r.end()?;
        Ok(Self {
            id,
            ordinal,
            payload,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ControlEnvelope {
    pub(crate) id: ControlBatchId,
    pub(crate) total: u64,
    pub(crate) counts: [u64; CONTROL_CLASS_COUNT],
    pub(crate) digest: [u8; 32],
}
impl ControlEnvelope {
    pub(crate) const ENCODED_LEN: usize = ENVELOPE_BYTES;
    fn validate(&self) -> Result<()> {
        self.id.validate()?;
        let sum = self.counts.iter().try_fold(0u64, |sum, n| {
            sum.checked_add(*n).context("control class count overflow")
        })?;
        ensure!(sum == self.total, "control total differs from class counts");
        Ok(())
    }
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut out = frame(SEAL_MAGIC, ENVELOPE_BYTES, self.id)?;
        put64(&mut out, self.total);
        for n in self.counts {
            put64(&mut out, n);
        }
        out.extend_from_slice(&self.digest);
        Ok(out)
    }
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == ENVELOPE_BYTES,
            "invalid control envelope length"
        );
        let (mut r, id) = read_frame(bytes, SEAL_MAGIC)?;
        let total = r.u64()?;
        let mut counts = [0; CONTROL_CLASS_COUNT];
        for n in &mut counts {
            *n = r.u64()?;
        }
        let digest = r.take(32)?.try_into().unwrap();
        r.end()?;
        let e = Self {
            id,
            total,
            counts,
            digest,
        };
        e.validate()?;
        Ok(e)
    }
}

/// Structural closure only. Not a certificate of complete capture or safe trim.
#[derive(Debug)]
pub(crate) struct ControlBatchAccumulator {
    id: ControlBatchId,
    records: BTreeMap<u64, ControlCarrier>,
    keys: BTreeSet<PayloadKey>,
    poisoned: bool,
}
impl ControlBatchAccumulator {
    pub(crate) fn new(id: ControlBatchId) -> Result<Self> {
        id.validate()?;
        Ok(Self {
            id,
            records: BTreeMap::new(),
            keys: BTreeSet::new(),
            poisoned: false,
        })
    }
    pub(crate) fn push(&mut self, carrier: ControlCarrier) -> Result<()> {
        ensure!(!self.poisoned, "control batch requires restart");
        let result = self.push_inner(carrier);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn push_inner(&mut self, c: ControlCarrier) -> Result<()> {
        ensure!(
            c.id == self.id,
            "control carrier scope/serial/nonce mismatch"
        );
        ensure!(
            c.ordinal > 0 && !self.records.contains_key(&c.ordinal),
            "duplicate or zero control ordinal"
        );
        // Check encoded size before retaining a caller-built payload as well.
        let n = c.payload.encoded_len()?;
        u32::try_from(
            CARRIER_BYTES
                .checked_add(n)
                .context("control frame overflow")?,
        )?;
        let key = c.payload.key()?;
        ensure!(
            !self.keys.contains(&key),
            "duplicate normalized control payload key"
        );
        self.keys.insert(key);
        self.records.insert(c.ordinal, c);
        Ok(())
    }
    /// Canonical digest: domain || encoded envelope with zero digest || complete
    /// encoded carrier frames in ordinal order. All lengths, keys, cuts/floors,
    /// scopes, nonce and class counts are included. No native-layout hashing.
    pub(crate) fn finish(self) -> Result<(ControlEnvelope, Vec<ControlCarrier>)> {
        ensure!(!self.poisoned, "control batch requires restart");
        if let Some(contract) = self.records.values().find_map(|c| match &c.payload {
            ControlPayload::CaptureContract(contract) => Some(contract),
            _ => None,
        }) {
            ensure!(
                contract.regions.contains(&self.id.scope),
                "capture publisher scope is not inventoried"
            );
            for record in self.records.values() {
                if let ControlPayload::Cut(cut) = &record.payload {
                    ensure!(
                        contract.streams.iter().any(
                            |s| matches!(&s.state, CapturedStreamState::Closed(c) if c == cut)
                        ),
                        "standalone cut differs from capture inventory"
                    );
                }
            }
        }
        let mut counts = [0u64; CONTROL_CLASS_COUNT];
        let mut total = 0u64;
        for (&ordinal, c) in &self.records {
            total = total.checked_add(1).context("control ordinal overflow")?;
            ensure!(ordinal == total, "control batch has ordinal hole");
            counts[c.payload.class().wire() as usize] += 1;
        }
        let mut envelope = ControlEnvelope {
            id: self.id,
            total,
            counts,
            digest: [0; 32],
        };
        let mut hash = Sha256::new();
        hash.update(DIGEST_DOMAIN);
        hash.update(envelope.encode()?);
        for c in self.records.values() {
            hash.update(c.encode()?);
        }
        envelope.digest = hash.finalize().into();
        Ok((envelope, self.records.into_values().collect()))
    }
    pub(crate) fn verify(self, expected: &ControlEnvelope) -> Result<Vec<ControlCarrier>> {
        expected.validate()?;
        let (actual, records) = self.finish()?;
        ensure!(&actual == expected, "control batch closure mismatch");
        Ok(records)
    }
}

fn validate_control_root(previous: Option<u64>, id: u64) -> Result<()> {
    ensure!(
        id < 1u64 << 60 && previous.is_none_or(|old| old < id),
        "control roots must be unique ordered object IDs"
    );
    Ok(())
}
fn validate_capture_region(previous: Option<&ControlScope>, scope: ControlScope) -> Result<()> {
    scope.validate()?;
    ensure!(
        previous.is_none_or(|old| old.region < scope.region),
        "capture regions must have unique ordered indices"
    );
    Ok(())
}
fn validate_capture_stream(
    previous: Option<&CapturedStream>,
    stream: &CapturedStream,
    dependencies: CaptureDependencyPolicy,
    inventoried: bool,
) -> Result<()> {
    ensure!(
        previous.is_none_or(|old| (old.scope, old.stream) < (stream.scope, stream.stream)),
        "capture streams must be unique and ordered"
    );
    stream.validate()?;
    ensure!(
        !matches!(stream.state, CapturedStreamState::SupersededPrefix(_))
            || dependencies == CaptureDependencyPolicy::RetainImmutableLayouts,
        "retained dependency policy cannot supersede maintenance"
    );
    ensure!(inventoried, "capture stream scope is not inventoried");
    Ok(())
}

fn encode_roots(out: &mut Vec<u8>, key: u64, version: u32, roots: &[u64]) -> Result<()> {
    put64(out, key);
    put32(out, version);
    put32(out, u32::try_from(roots.len())?);
    for id in roots {
        put64(out, *id);
    }
    Ok(())
}
fn put32(out: &mut Vec<u8>, n: u32) {
    out.extend_from_slice(&n.to_le_bytes());
}
fn put64(out: &mut Vec<u8>, n: u64) {
    out.extend_from_slice(&n.to_le_bytes());
}
fn frame(magic: &[u8; 8], len: usize, id: ControlBatchId) -> Result<Vec<u8>> {
    let len32 = u32::try_from(len).context("control frame exceeds u32 length")?;
    let mut out = Vec::new();
    out.try_reserve_exact(len)
        .context("control frame allocation failed")?;
    out.extend_from_slice(magic);
    put32(&mut out, len32);
    id.encode(&mut out);
    Ok(out)
}
fn read_frame<'a>(bytes: &'a [u8], magic: &[u8; 8]) -> Result<(Reader<'a>, ControlBatchId)> {
    ensure!(
        bytes.len() >= COMMON_BYTES && u32::try_from(bytes.len()).is_ok(),
        "invalid control frame length"
    );
    let mut r = Reader::new(bytes);
    ensure!(r.take(8)? == magic, "unknown control schema");
    ensure!(
        r.u32()? as usize == bytes.len(),
        "control frame length mismatch"
    );
    let id = ControlBatchId::decode(&mut r)?;
    Ok((r, id))
}
pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }
    fn remaining(&self) -> usize {
        self.bytes.len() - self.at
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(n)
            .context("control decode offset overflow")?;
        let bytes = self
            .bytes
            .get(self.at..end)
            .context("truncated control frame")?;
        self.at = end;
        Ok(bytes)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn end(&self) -> Result<()> {
        ensure!(self.remaining() == 0, "trailing control bytes");
        Ok(())
    }
}

#[cfg(feature = "transaction-gc-offset-moving")]
pub(crate) mod moving;

mod ranged;
pub(crate) use ranged::{CarrierBatchVerifier, CarrierDecodeCursor, DecodedCarrier};

#[cfg(test)]
mod tests;
