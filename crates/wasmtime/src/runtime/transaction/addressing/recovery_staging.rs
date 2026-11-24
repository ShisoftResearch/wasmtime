//! The recovery staging of an addressing mode (`Addressing::Recovery`).
//!
//! Scan recovery can rebuild mode state from the recovered region (the
//! physical chain index of offset addressing). That work is staged inside the
//! scan-recovery callback and applied after the Store leaves the scan
//! callbacks, before live metadata is installed. A mode names its staging as a
//! provided type (`type Recovery: RecoveryStaging<Addressing = Self>`); the
//! Store's recovery (`store.rs`) calls it through `SelectedRecoveryStaging`.
//! A mode that stages nothing names the shared [`NoRecoveryStaging`].

use super::super::region_runtime::{PersistentGcRegionPermit, TransactionRegionRuntime};
use super::super::state::TransactionStateG;
use super::Addressing;
use crate::prelude::*;
use crate::runtime::vm::RecoveredRegion;
use core::marker::PhantomData;

/// Mode-specific recovery from a recovered region: staged inside scan
/// recovery, applied after it.
///
/// The staging names its mode as an associated type, not a trait parameter,
/// so a call through `SelectedRecoveryStaging` resolves to one impl while the
/// state it takes is still written as a projection of the mode's bundle.
///
/// Implemented by [`NoRecoveryStaging`] (the object table) and
/// `DirectRecoveryStaging` (`addressing/offset.rs`: the physical chain
/// index); reached as `SelectedRecoveryStaging`. The one caller is the
/// Store's open of recovered persistent storage (`store.rs`, inside
/// `transition_to_recovered_persistent_storage`): `prepare_recovered_install`
/// inside the scan-recovery callback, before the recovered objects are
/// materialized, and `install_recovered_staging` after the callback
/// returned, before the recovered runtime and state are installed. If
/// either fails, the open fails before the recovered state is installed.
/// M02 2.4.
///
/// # Implementing
///
/// A mode without recovery staging names `NoRecoveryStaging<Self>` as its
/// `Addressing::Recovery`. A mode with staging adds a unit type in its own
/// module (offsets: `DirectRecoveryStaging`, `addressing/offset.rs`) whose
/// `Addressing` is the mode, and names it. Checklist: component manual M04
/// 4.10, step 1.
pub(crate) trait RecoveryStaging: 'static {
    /// The addressing mode this staging belongs to; its
    /// `Addressing::Recovery` names this type back. `A` for
    /// `NoRecoveryStaging<A>`, `PersistentOffset` for `DirectRecoveryStaging`.
    type Addressing: Addressing;
    /// Recovery work staged inside scan recovery, before the Store takes its
    /// runtime locks (the physical chain rebuild in offset addressing),
    /// handed from `prepare_recovered_install` to `install_recovered_staging`
    /// by value. `()` for the object table; `PreparedDirectChainInstall` for
    /// offsets (the rebuilt chain registry, the forward-cell writes, the
    /// orphan-birth count, and the pinned mapped source and incarnation they
    /// were read from).
    type Install: Send;

    /// Stage mode-specific recovery from the recovered region, inside the
    /// scan-recovery callback, while mapped reads of the region are still
    /// borrowed. It writes nothing: offsets plan the physical version chains
    /// and their forward-cell repairs from the recovered region with the
    /// state's recovery GC reader (`direct_chain_recovery::plan`), pin the
    /// native mapped source, and fail on an inconsistent plan (a duplicate
    /// version, a member without an outcome), a changed source or a missing
    /// reader. An error fails the open.
    fn prepare_recovered_install(
        state: &TransactionStateG<<Self::Addressing as Addressing>::Components>,
        recovered: &RecoveredRegion,
    ) -> Result<Self::Install>;
    /// Apply staged recovery after leaving the scan callbacks and every mapped
    /// read borrow, before live metadata is installed. `runtime` is the live
    /// region runtime, `staged` the recovery runtime that becomes live
    /// afterwards, and `permit` the GC-region admission held through the
    /// open. Offsets validate the permit, the storage owner and the pinned
    /// source, install the rebuilt chain registry into `staged`, latch
    /// `runtime` as needing direct-chain recovery (closing user admission;
    /// only the final recovered install reopens it), write the rebuilt
    /// forward cells, and count the orphan births dropped (rule B). The
    /// object table does nothing.
    fn install_recovered_staging(
        install: Self::Install,
        runtime: &TransactionRegionRuntime,
        staged: &TransactionRegionRuntime,
        permit: &PersistentGcRegionPermit,
    ) -> Result<()>;
}

/// The recovery staging of a mode that stages nothing (`RecoveryStaging`):
/// no install (`Install = ()`), and both hooks succeed without effect. A
/// type, never a value.
///
/// **Selected by:** `ObjectTableAddressing` names `NoRecoveryStaging<Self>`
/// as its `Addressing::Recovery`, so it is `SelectedRecoveryStaging` in the
/// default build (no `transaction-address-offset`).
///
/// **Compared with siblings:** `DirectRecoveryStaging` (offsets) plans the
/// physical version chains and forward-cell repairs inside scan recovery and
/// installs the rebuilt chain registry after it. The object table keeps no
/// physical chains, so it has nothing to stage beyond the shared recovery.
///
/// **State:** stateless; field `0` is a `PhantomData<fn() -> A>` that only
/// names the mode `A`.
///
/// **Hot path:** cold (once per open of recovered storage); both hooks are
/// `#[inline(always)]` no-ops.
///
/// Manual: M04 4.5 (Addressing component); M02 2.4 (Recovery entry points).
pub(crate) struct NoRecoveryStaging<A>(PhantomData<fn() -> A>);

impl<A: Addressing> RecoveryStaging for NoRecoveryStaging<A> {
    type Addressing = A;
    type Install = ();

    #[inline(always)]
    fn prepare_recovered_install(
        _state: &TransactionStateG<A::Components>,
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
