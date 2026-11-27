//! The durable GC record format of an addressing mode (`Addressing::Gc`).
//!
//! The persistent GC writes control seals, carriers and copy certificates
//! whose identifiers and shape depend on what a reference word names. These
//! facts are not about the word itself: they are the GC's durable format,
//! which the mode parameterises. A mode names its format as a provided type
//! (`type Gc: GcRecordFormat`), and the GC code (`persist/gc_control.rs`,
//! `persist/gc_copy/`, `collector.rs`, `components/derived.rs`,
//! `state/control_capture.rs`) reads the selected one through
//! [`SelectedGcFormat`].
//!
//! Every format type is compiled into every build, so the public mirrors in
//! `components.rs` read the offset formats' values for builds without
//! offsets. Offsets have two formats; `transaction-gc-offset-moving`
//! selects between them in one place ([`SelectedOffsetGcFormat`]).

use super::super::direct_address::PersistentDirectRef;
use super::super::persist::GcObjectRecordRef;
use super::{Addressing, SelectedAddressing};
use crate::prelude::*;

/// The durable GC record format of an addressing mode: the identifiers of
/// its control records, the size of a control envelope, how a cycle
/// certifies a survivor, and the framing a survivor witness checks.
///
/// The identifiers are format identifiers: a format (or a format revision)
/// that changes what a record means takes values no other format uses, so a
/// store written under one never validates under another (asserted below
/// for the formats this crate knows).
///
/// Implemented by [`ObjectTableGcFormat`] (revision 4), [`OffsetGcFormat`]
/// (revision 8) and [`OffsetMovingGcFormat`] (revision 9); every format type
/// is compiled into every build. The selected mode's is
/// [`SelectedGcFormat`], and the offsets' of this build
/// [`SelectedOffsetGcFormat`]. Only constants and one cold hook: the GC
/// reads them as `<SelectedGcFormat as GcRecordFormat>::..` in
/// `persist/gc_control.rs` (frames and digests), `persist/gc_copy/`
/// (certificate validation), `direct_gc.rs`, `collector.rs`,
/// `components/derived.rs`, `state.rs`, `state/control_capture*.rs` and
/// `durable_gc/cleaner.rs` (through `survivor_proof`); the public mirrors
/// on `TransactionAddressingMode` read them for compatibility rule 5. M03
/// 3.4, M04 4.5 ("Who owns each member").
///
/// # Implementing
///
/// A new mode, or a new revision of a mode's records, adds a unit type here
/// with fresh `GC_SEAL_MAGIC`, `GC_CARRIER_MAGIC` and
/// `GC_CLOSURE_TAG` values, adds it to the distinctness assertion, and names
/// it as its `Addressing::Gc`. Every format must certify survivors somehow
/// (`GC_WITNESSES_SURVIVORS || GC_COPIES_SURVIVORS`, asserted for the selected
/// mode in `addressing.rs`), and its public mirrors
/// (`TransactionAddressingMode::gc_witnesses_survivors`, `gc_moving_epoch`)
/// read it. A format whose witnessed records need more than the shared
/// witness rules overrides `validate_survivor_witness`. Checklist: component
/// manual M04 4.10, step 8.
pub(crate) trait GcRecordFormat: 'static {
    /// Durable seal-record magic (gc_control). A format identifier: a mode
    /// (or a mode's format revision) that changes what a seal means takes a
    /// new value, so older or foreign seals are refused. `persist/gc_control.rs`
    /// frames every control seal (envelope) with it (`SEAL_MAGIC`) and
    /// rejects a seal whose frame carries another magic when it reads one
    /// back (recovery, selection). `GCSL0004`, `GCSL0008`, `GCSL0009`.
    /// Renamed 2026-11-27 from `GC_SELECTION_MAGIC`, bytes unchanged.
    const GC_SEAL_MAGIC: &'static [u8; 8];
    /// Durable carrier-record magic (gc_control); versioned like
    /// `GC_SEAL_MAGIC`. Frames every control carrier record
    /// (`CARRIER_MAGIC`), checked when a carrier is decoded. `GCCR0004`,
    /// `GCCR0008`, `GCCR0009`. Not the copy-certificate magic: a copy
    /// certificate a carrier holds is framed by its own `GCRL2` (copy) or
    /// `GCIP1` (in-place witness), `persist/gc_copy/certificate.rs`, the same
    /// in every format. Renamed 2026-11-27 from `GC_CERTIFICATE_MAGIC`, bytes
    /// unchanged.
    const GC_CARRIER_MAGIC: &'static [u8; 8];
    /// Durable control-closure digest domain (gc_control); versioned like
    /// `GC_SEAL_MAGIC`, since it separates the digests of different
    /// formats. Hashed first into the closure digest a seal commits to
    /// (`DIGEST_DOMAIN`, ahead of the envelope and every carrier record), so
    /// a closure digested under one format never matches under another.
    const GC_CLOSURE_TAG: &'static [u8];
    /// Number of durable control classes (gc_control): the length of the
    /// per-class count array in a control envelope, so it fixes the envelope
    /// size. Must cover every wire class the mode's controls can carry. Read
    /// as `gc_control::CONTROL_CLASS_COUNT` (envelope size, the ranged
    /// carrier scan's counts). 7 for the object table (classes 0-6); 12 for
    /// both offset formats: classes 7-10 are the moving epoch's (counted but
    /// never written without it) and 11 is chain members.
    const CONTROL_CLASS_COUNT: usize;
    /// The control seal can certify a survivor where it lies: an in-place
    /// witness (GCIP1) that names the survivor's current record, written by
    /// no copy and committed only by the selected seal. Retirement keeps every
    /// chunk a selected carrier names. Sound because a capture certifies only
    /// immutable records (`LoggingScheme::CERTIFIED_COPY_ALLOWED`). Object
    /// table and offsets both can. Compatibility rule 5 reads it: a scheme
    /// whose control capture cannot be skipped needs it for a
    /// `TransactionGcReclamation::NonMoving` cycle. Also read by
    /// `survivor_proof` and by copy-certificate validation
    /// (`persist/gc_copy/certificate.rs`), which accepts a GCIP1 witness only
    /// when it is true. True for every format today.
    const GC_WITNESSES_SURVIVORS: bool;
    /// A compacting cycle copies survivors (the mixed-chunk cleaner, and the
    /// control capture for each survivor still at its ordinary publication,
    /// batching small ones), and a committed physical copy (GCRL2) is a proof
    /// kind of this mode (object table). Offsets never copy outside the moving
    /// epoch: every survivor is witnessed. `survivor_proof` combines the two
    /// facts with the cycle's reclamation. When false, copy-certificate
    /// validation treats every certificate as a witness, explicit object
    /// compaction (`compact_persistent_object_chunks`) is refused, and the
    /// derived `IN_PLACE_COMPACTION` and the collectors' `MOVING` capability
    /// (`collector.rs`, outside the moving epoch) are off.
    const GC_COPIES_SURVIVORS: bool;
    /// The control seal also carries each survivor's physical version-chain
    /// members (offsets: references name records, so older members stay
    /// addressable). The object table resolves identities and has no chains.
    /// Asserted equal to `Addressing::OUT_OF_PLACE_HISTORY_IN_RECORDS`. When
    /// true, the post-mark control capture runs under every logging scheme
    /// (`components::derived::CONTROL_CAPTURE_RUNS`), the capture records
    /// chain members and type layouts (`state/control_capture*.rs`), and a
    /// whole-dead postmark becomes a control postmark, so dead bodies retire
    /// only after the new topology seal is installed (`state.rs`).
    const GC_CHAIN_MEMBERS: bool;
    /// A completed cycle of a collector with offset relocation
    /// (`PersistentCollector::OFFSET_RELOCATION`) ends with an exclusive
    /// epoch that copies the whole live graph and rewrites its physical
    /// references (offsets with `transaction-gc-offset-moving`). Its control
    /// authority is bootstrapped for that epoch before marking, so a cycle
    /// cannot skip it (compatibility rule 5). The object table relocates
    /// through its identities instead and has no such epoch. The epoch's
    /// records and capture state are `Addressing::MovingEpoch`. True only for
    /// [`OffsetMovingGcFormat`]. Read by `collector.rs` (a collector's
    /// `MOVING_EPOCH` and `MOVING`, and the addressing column of its durable
    /// `RECOVERY_FORMAT` code) and, through the mirror
    /// `TransactionAddressingMode::gc_moving_epoch`, by rule 5.
    const GC_MOVING_EPOCH: bool;

    /// Mode-specific framing of a record an in-place survivor witness
    /// (GCIP1) names, beyond the shared witness rules (original ordinary
    /// source, no predecessor, unchanged record; `direct_gc.rs`). The object
    /// table accepts any validated record; offsets need a direct reference in
    /// one region (`validate_direct_survivor_witness`). Called by
    /// `direct_gc::validate_in_place`, which `GcCopyCertificate::validate`
    /// (`persist/gc_copy/certificate.rs`) runs for every witness certificate,
    /// and for every certificate of a format that does not copy; an error
    /// rejects the certificate. The provided body accepts; both offset
    /// formats override it.
    fn validate_survivor_witness(record: &GcObjectRecordRef) -> Result<()> {
        let _ = record;
        Ok(())
    }
}

/// The object table's GC record format (`GcRecordFormat`, revision 4:
/// `GCSL0004`, `GCCR0004`, closure tag `...-closure-v4`): survivors certified
/// by a physical copy (GCRL2) or an in-place witness (GCIP1), no chain
/// members, no moving epoch, 7 control classes (0-6).
///
/// **Selected by:** `Addressing::Gc` of `ObjectTableAddressing`, so it is
/// [`SelectedGcFormat`] in the default build. Compiled into every build (the
/// public mirrors read it).
///
/// **Compared with siblings:** the only format that copies survivors
/// (`GC_COPIES_SURVIVORS`): a `Compacting` cycle copies them out of mixed
/// chunks and a `NonMoving` one witnesses them where they lie
/// (`survivor_proof`). Identities make a copy invisible to references, so it
/// needs no chain members and no moving epoch. `OffsetGcFormat` and
/// `OffsetMovingGcFormat` only witness outside the moving epoch and carry
/// chain members.
///
/// **State:** stateless marker; constants only. Keeps the provided
/// `validate_survivor_witness` (accepts any validated record).
///
/// **Hot path:** cold: read by GC control framing, certificate validation
/// and capture, never on a transaction's read, write or commit.
///
/// Manual: M03 3.4.7 (Post-mark maintenance); M04 4.5 ("Who owns each
/// member").
#[derive(Debug)]
pub(crate) struct ObjectTableGcFormat;

impl GcRecordFormat for ObjectTableGcFormat {
    const GC_SEAL_MAGIC: &'static [u8; 8] = b"GCSL0004";
    const GC_CARRIER_MAGIC: &'static [u8; 8] = b"GCCR0004";
    const GC_CLOSURE_TAG: &'static [u8] = b"wasmtime-transaction-control-closure-v4\0";
    const CONTROL_CLASS_COUNT: usize = 7;
    const GC_WITNESSES_SURVIVORS: bool = true;
    const GC_COPIES_SURVIVORS: bool = true;
    const GC_CHAIN_MEMBERS: bool = false;
    const GC_MOVING_EPOCH: bool = false;
}

/// The offsets' GC record format without the moving epoch (`GcRecordFormat`,
/// revision 8: `GCSL0008`, `GCCR0008`, closure tag
/// `...-closure-v8-chain-members`): witnessed survivors and the seal's chain
/// members, 12 control classes (7-10 reserved for the moving epoch, counted
/// but never written; 11 chain members).
///
/// **Selected by:** [`SelectedOffsetGcFormat`] when
/// `transaction-gc-offset-moving` is off, which `PersistentOffset` names as
/// its `Addressing::Gc` (`transaction-address-offset` builds). Compiled into
/// every build.
///
/// **Compared with siblings:** `ObjectTableGcFormat` may copy survivors,
/// since identities hide a copy; an offset word names a record, so this
/// format never copies (`GC_COPIES_SURVIVORS` false): every survivor gets an
/// in-place witness (GCIP1), and nothing moves. The seal also carries each
/// survivor's version-chain members (`GC_CHAIN_MEMBERS`). The trade-off is
/// space: a chunk holding any live version stays. `OffsetMovingGcFormat` is
/// the same plus the moving epoch's records.
///
/// **State:** stateless marker; constants only.
///
/// **Hot path:** cold (GC only).
///
/// Manual: M03 3.4.7 (Post-mark maintenance); M04 4.5 ("Persistent
/// offsets").
#[derive(Debug)]
pub(crate) struct OffsetGcFormat;

impl GcRecordFormat for OffsetGcFormat {
    const GC_SEAL_MAGIC: &'static [u8; 8] = b"GCSL0008";
    const GC_CARRIER_MAGIC: &'static [u8; 8] = b"GCCR0008";
    const GC_CLOSURE_TAG: &'static [u8] =
        b"wasmtime-transaction-control-closure-v8-chain-members\0";
    const CONTROL_CLASS_COUNT: usize = 12;
    const GC_WITNESSES_SURVIVORS: bool = true;
    const GC_COPIES_SURVIVORS: bool = false;
    const GC_CHAIN_MEMBERS: bool = true;
    const GC_MOVING_EPOCH: bool = false;

    /// Overrides the provided body: the record must lie in region 0 and form
    /// a valid direct reference (`validate_direct_survivor_witness`).
    #[inline]
    fn validate_survivor_witness(record: &GcObjectRecordRef) -> Result<()> {
        validate_direct_survivor_witness::<Self>(record)
    }
}

/// The offsets' GC record format with the moving epoch (`GcRecordFormat`,
/// revision 9: `GCSL0009`, `GCCR0009`, closure tag
/// `...-closure-v9-normalized-members`): as revision 8, plus the moving
/// epoch's control records (wire classes 7-10) and normalized chain members.
///
/// **Selected by:** the cargo feature `transaction-gc-offset-moving` (which
/// implies `transaction-address-offset`), as [`SelectedOffsetGcFormat`] and
/// so `PersistentOffset`'s `Addressing::Gc`. Compiled into every build.
///
/// **Compared with siblings:** the only format with `GC_MOVING_EPOCH`: a
/// completed cycle of a collector with offset relocation (`RetainedGraph`,
/// `ParallelSnapshot`) ends with an exclusive epoch that copies the whole
/// live graph and rewrites every physical word, reclaiming the space
/// `OffsetGcFormat` leaves behind. The epoch's control is bootstrapped
/// before marking and cannot be skipped, so compatibility rule 5 refuses
/// `NonMoving` reclamation for those collectors. `ObjectTableGcFormat`
/// moves through identities instead and needs no epoch.
///
/// **State:** stateless marker; constants only.
///
/// **Hot path:** cold (GC only); the epoch itself is exclusive (no
/// transaction runs during it).
///
/// Manual: M03 3.4.7 (Post-mark maintenance); M04 4.5 ("Persistent
/// offsets").
#[derive(Debug)]
pub(crate) struct OffsetMovingGcFormat;

impl GcRecordFormat for OffsetMovingGcFormat {
    const GC_SEAL_MAGIC: &'static [u8; 8] = b"GCSL0009";
    const GC_CARRIER_MAGIC: &'static [u8; 8] = b"GCCR0009";
    const GC_CLOSURE_TAG: &'static [u8] =
        b"wasmtime-transaction-control-closure-v9-normalized-members\0";
    const CONTROL_CLASS_COUNT: usize = 12;
    const GC_WITNESSES_SURVIVORS: bool = true;
    const GC_COPIES_SURVIVORS: bool = false;
    const GC_CHAIN_MEMBERS: bool = true;
    const GC_MOVING_EPOCH: bool = true;

    /// Overrides the provided body with the same direct-reference framing as
    /// `OffsetGcFormat`.
    #[inline]
    fn validate_survivor_witness(record: &GcObjectRecordRef) -> Result<()> {
        validate_direct_survivor_witness::<Self>(record)
    }
}

/// The offsets' witness framing, shared by both offset formats: a witnessed
/// record lies in the one native region, and its block, offset and generation
/// form a valid direct reference (`PersistentDirectRef::new`).
///
/// Generic over the calling format `F` so that only a build that calls an
/// offset format's hook (an offset build) compiles it: a non-generic helper
/// called from an inlinable hook would be exported, and compiled, in every
/// build. Kept out of line, as the offsets' hook was before it moved here:
/// witness validation is cold, and its caller (`direct_gc.rs`) stays as it
/// was.
#[inline(never)]
fn validate_direct_survivor_witness<F: GcRecordFormat>(record: &GcObjectRecordRef) -> Result<()> {
    ensure!(record.region == 0, "direct GC requires one native region");
    PersistentDirectRef::new(
        u64::from(record.block) * crate::runtime::vm::block_region::BLOCK_SIZE as u64
            + u64::from(record.offset),
        record.generation,
    )?;
    Ok(())
}

cfg_select! {
    feature = "transaction-gc-offset-moving" => {
        /// The offsets' GC record format in this build: the moving one,
        /// `OffsetMovingGcFormat`, selected by `transaction-gc-offset-moving`.
        /// The other arm selects `OffsetGcFormat`. `PersistentOffset` names
        /// this alias as its `Addressing::Gc`.
        pub(crate) type SelectedOffsetGcFormat = OffsetMovingGcFormat;
    }
    _ => {
        /// The offsets' GC record format in this build: `OffsetGcFormat`,
        /// without the moving epoch (`transaction-gc-offset-moving` is off).
        /// The other arm selects `OffsetMovingGcFormat`. Defined in every
        /// build; only offset builds name it as a mode's `Addressing::Gc`.
        pub(crate) type SelectedOffsetGcFormat = OffsetGcFormat;
    }
}

/// The GC record format of the selected addressing mode (`Addressing::Gc` of
/// `SelectedAddressing`): `ObjectTableGcFormat` by default,
/// `SelectedOffsetGcFormat` with `transaction-address-offset`. The GC reads
/// every format fact through this name.
pub(crate) type SelectedGcFormat = <SelectedAddressing as Addressing>::Gc;

/// Byte equality usable in a constant.
const fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// `F` and `G` share no format identifier: neither magic nor the digest
/// domain.
const fn gc_formats_distinct<F: GcRecordFormat, G: GcRecordFormat>() -> bool {
    !bytes_eq(F::GC_SEAL_MAGIC, G::GC_SEAL_MAGIC)
        && !bytes_eq(F::GC_CARRIER_MAGIC, G::GC_CARRIER_MAGIC)
        && !bytes_eq(F::GC_CLOSURE_TAG, G::GC_CLOSURE_TAG)
}

// The durable bytes of every format identifier, pinned: renaming a constant
// must never change what a store holds (the 2026-11-27 renames of the seal
// and carrier magics kept them).
const _: () = assert!(
    bytes_eq(ObjectTableGcFormat::GC_SEAL_MAGIC, b"GCSL0004")
        && bytes_eq(ObjectTableGcFormat::GC_CARRIER_MAGIC, b"GCCR0004")
        && bytes_eq(OffsetGcFormat::GC_SEAL_MAGIC, b"GCSL0008")
        && bytes_eq(OffsetGcFormat::GC_CARRIER_MAGIC, b"GCCR0008")
        && bytes_eq(OffsetMovingGcFormat::GC_SEAL_MAGIC, b"GCSL0009")
        && bytes_eq(OffsetMovingGcFormat::GC_CARRIER_MAGIC, b"GCCR0009")
        && bytes_eq(
            ObjectTableGcFormat::GC_CLOSURE_TAG,
            b"wasmtime-transaction-control-closure-v4\0"
        )
        && bytes_eq(
            OffsetGcFormat::GC_CLOSURE_TAG,
            b"wasmtime-transaction-control-closure-v8-chain-members\0"
        )
        && bytes_eq(
            OffsetMovingGcFormat::GC_CLOSURE_TAG,
            b"wasmtime-transaction-control-closure-v9-normalized-members\0"
        )
);

// The formats are identifiers: no two share a magic or a digest domain, so a
// store written under one never validates under another.
const _: () = assert!(
    gc_formats_distinct::<ObjectTableGcFormat, OffsetGcFormat>()
        && gc_formats_distinct::<ObjectTableGcFormat, OffsetMovingGcFormat>()
        && gc_formats_distinct::<OffsetGcFormat, OffsetMovingGcFormat>()
);
