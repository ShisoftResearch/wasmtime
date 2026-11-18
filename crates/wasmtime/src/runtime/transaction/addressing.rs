//! Persistent addressing modes. A mode names what a persistent reference word
//! denotes and how a read resolves it. Only the items needed by the first
//! generic-addressing steps live here; later steps extend the trait.

use super::{TransactionAddressingMode, TransactionBuildComponents};

/// Persistent addressing: what a persistent reference word names.
pub(crate) trait Addressing: 'static + Sized + Send + Sync {
    /// The addressing mode this type stands for.
    const MODE: TransactionAddressingMode;
    /// The mode lets persistent GC relocate a live object while references to
    /// it stay valid (object table: identities are indirect; offsets: only
    /// with the forwarding machinery of `transaction-gc-offset-moving`).
    /// Whether a cycle actually moves objects also needs the collector's
    /// `PersistentCollector::MOVING`. Interleaved marking is a collector
    /// property and deliberately not part of this trait.
    const RELOCATION: bool;
    /// Undo/Redo in-place logging is allowed.
    const IN_PLACE_LOGGING: bool;
    /// Durable seal-record magic (gc_control).
    const GC_SELECTION_MAGIC: &'static [u8; 8];
    /// Durable carrier-record magic (gc_control).
    const GC_CERTIFICATE_MAGIC: &'static [u8; 8];
    /// Durable control-closure digest domain (gc_control).
    const GC_CLOSURE_TAG: &'static [u8];
    /// Number of durable control classes (gc_control).
    const CONTROL_CLASS_COUNT: usize;

    /// What a persistent reference inside a durable record denotes.
    type PersistentRef: Copy + Eq + core::hash::Hash + core::fmt::Debug;
    /// Machine word of a transactional reference in Wasm and libcalls.
    type RefBits: Copy + Eq + core::fmt::Debug + Into<u64>;
    /// Resolved physical location of a record.
    type RecordPointer: Copy + Eq + core::fmt::Debug;
}

/// Object-table addressing: stable object identities resolved through the
/// object table.
#[derive(Debug)]
pub(crate) struct ObjectTableAddressing;

impl Addressing for ObjectTableAddressing {
    const MODE: TransactionAddressingMode = TransactionAddressingMode::ObjectTable;
    const RELOCATION: bool = true;
    const IN_PLACE_LOGGING: bool = true;
    const GC_SELECTION_MAGIC: &'static [u8; 8] = b"GCSL0004";
    const GC_CERTIFICATE_MAGIC: &'static [u8; 8] = b"GCCR0004";
    const GC_CLOSURE_TAG: &'static [u8] = b"wasmtime-transaction-control-closure-v4\0";
    const CONTROL_CLASS_COUNT: usize = 7;

    type PersistentRef = super::ObjectId;
    type RefBits = wasmtime_environ::TransactionRefBits;
    type RecordPointer = super::persist::DurableDataRecordPointer;
}

/// Persistent-offset addressing: physical storage offsets with generations.
#[cfg(feature = "transaction-address-offset")]
#[derive(Debug)]
pub(crate) struct PersistentOffset;

#[cfg(feature = "transaction-address-offset")]
impl Addressing for PersistentOffset {
    const MODE: TransactionAddressingMode = TransactionAddressingMode::PersistentOffset;
    const RELOCATION: bool = cfg!(feature = "transaction-gc-offset-moving");
    const IN_PLACE_LOGGING: bool = false;
    const GC_SELECTION_MAGIC: &'static [u8; 8] = if cfg!(feature = "transaction-gc-offset-moving") {
        b"GCSL0009"
    } else {
        b"GCSL0008"
    };
    const GC_CERTIFICATE_MAGIC: &'static [u8; 8] =
        if cfg!(feature = "transaction-gc-offset-moving") {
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

    type PersistentRef = super::direct_address::PersistentDirectRef;
    type RefBits = wasmtime_environ::TransactionRefBits;
    type RecordPointer = super::direct_address::PersistentDirectRef;
}

/// The addressing mode selected for this build.
#[cfg(feature = "transaction-address-offset")]
pub(crate) type SelectedAddressing = PersistentOffset;
/// The addressing mode selected for this build.
#[cfg(not(feature = "transaction-address-offset"))]
pub(crate) type SelectedAddressing = ObjectTableAddressing;

// The selected addressing mode must be the one the build components report.
const _: () = assert!(matches!(
    (
        <SelectedAddressing as Addressing>::MODE,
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
