//! Persistent addressing modes. A mode names what a persistent reference word
//! denotes and how a read resolves it. Only the items needed by the first
//! generic-addressing steps live here; later steps extend the trait.

use super::{TransactionAddressingMode, TransactionBuildComponents};

/// Persistent addressing: what a persistent reference word names.
pub(crate) trait Addressing: 'static + Sized + Send + Sync {
    /// The addressing mode this type stands for.
    const MODE: TransactionAddressingMode;
    /// Persistent GC may relocate live objects.
    const MOVING_GC: bool;
    /// Interleaved (concurrent) marking is supported.
    const INTERLEAVED_GC: bool;
    /// Undo/Redo in-place logging is allowed.
    const IN_PLACE_LOGGING: bool;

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
    const MOVING_GC: bool = true;
    const INTERLEAVED_GC: bool = true;
    const IN_PLACE_LOGGING: bool = true;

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
    const MOVING_GC: bool = cfg!(feature = "transaction-gc-offset-moving");
    const INTERLEAVED_GC: bool = false;
    const IN_PLACE_LOGGING: bool = false;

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
