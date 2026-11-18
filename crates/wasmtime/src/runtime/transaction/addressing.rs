//! Persistent addressing modes. A mode names what a persistent reference word
//! denotes and how a read resolves it. Only the items needed by the first
//! generic-addressing steps live here; later steps extend the trait.

use super::state::TransactionStateG;
use super::{TransactionAddressingMode, TransactionBuildComponents};
use crate::prelude::*;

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
    /// Per-Store mutator state, kept behind one lock in the transaction state.
    type Mutator: Default + Send + core::fmt::Debug;
    /// Other per-Store mode state (direct commit publication state in offset
    /// addressing, nothing for the object table).
    type StateExt: Default + Send + core::fmt::Debug;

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
    type Mutator = super::state::TableMutatorState;
    type StateExt = ();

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
    type Mutator = super::state::DirectMutatorState;
    type StateExt = super::state::DirectStateExt;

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
